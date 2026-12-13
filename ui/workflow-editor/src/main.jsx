import React, { useState, useMemo, useEffect, useCallback, useRef } from "react";
import { createRoot } from "react-dom/client";
import "./styles.css";

const HOST_SHORT = { agy: "AGY", claude: "CC", codex: "CDX", cursor: "CSR", inherit: "默", auto: "自" };

const FALLBACK_MODELS = {
  claude: [
    { id: "opus", label: "Claude Opus (latest)" },
    { id: "sonnet", label: "Claude Sonnet (latest)" },
    { id: "haiku", label: "Claude Haiku (latest)" },
  ],
  codex: [{ id: "gpt-5.4", label: "gpt-5.4" }],
  agy: [],
  cursor: [
    { id: "auto", label: "Auto" },
    { id: "claude-4-sonnet", label: "Claude 4 Sonnet" },
    { id: "claude-4-opus", label: "Claude 4 Opus" },
    { id: "gpt-5", label: "GPT-5" },
  ],
};

function modelsForHost(agent, hostModels) {
  const key = (agent || "inherit").toLowerCase();
  let raw = null;
  if (hostModels && !Array.isArray(hostModels) && Array.isArray(hostModels[key])) {
    raw = hostModels[key];
  } else if (Array.isArray(hostModels)) {
    const found = hostModels.find((a) => (a.agent || a.id) === key);
    if (found && Array.isArray(found.models)) raw = found.models;
  }
  if (raw && raw.length > 0) {
    return raw.map((m) =>
      typeof m === "string"
        ? { id: m, label: m }
        : { id: m.id || m.slug, label: m.label || m.display_name || m.id }
    );
  }
  return FALLBACK_MODELS[key] || [];
}

function uid(prefix) {
  return `${prefix}-${Math.random().toString(36).slice(2, 7)}`;
}

function makeStage(name, agent = "inherit", model = "", instructions = "", confirm = false, id = null, skills = []) {
  return {
    id: id || uid("stage"),
    name,
    agent,
    model: model || "",
    instructions: instructions || "",
    confirm: Boolean(confirm),
    skills,
  };
}

function parseLayout(rawLayout) {
  if (!rawLayout) return null;
  if (typeof rawLayout === "string") {
    try {
      return JSON.parse(rawLayout);
    } catch {
      return null;
    }
  }
  return typeof rawLayout === "object" ? rawLayout : null;
}

function workflowToBlocks(wf, lang) {
  const tr = (zh, en) => (lang === "en" ? en : zh);
  const parsed = parseLayout(wf?.layout);
  if (Array.isArray(parsed?.blocks) && parsed.blocks.length > 0) {
    return JSON.parse(JSON.stringify(parsed.blocks));
  }
  const stages = Array.isArray(wf?.stages) && wf.stages.length > 0
    ? wf.stages
    : [{ name: tr("执行", "Execute"), agent: "inherit", model: "", instructions: "", confirm_before_next: false }];
  const blocks = [];
  for (const [idx, s] of stages.entries()) {
    const stage = makeStage(s.name || tr(`阶段 ${idx + 1}`, `Stage ${idx + 1}`), s.agent, s.model,
      s.instructions, s.confirm_before_next, `stage-${idx + 1}`, s.skills);
    if (s.parallel_group) {
      const last = blocks.at(-1);
      if (last?.type === "parallel" && last.id === s.parallel_group) last.stages.push(stage);
      else blocks.push({ id: s.parallel_group, type: "parallel", stages: [stage] });
    } else {
      blocks.push({ id: stage.id, type: "agent", stage });
    }
  }
  return blocks;
}

// Loop steps in saved layouts are either a stage or a parallel block.
function mapWorkflowStages(blocks, transform) {
  const mapStep = (step) => step.type === "parallel"
    ? { ...step, stages: step.stages.map(s => transform(s, step.id)) }
    : transform(step);
  return blocks.map((block) => {
    if (block.type === "loop") return { ...block, stages: (block.stages || []).map(mapStep) };
    if (block.type === "parallel") return mapStep(block);
    return { ...block, stage: transform(block.stage) };
  });
}

function workflowStages(blocks) {
  const stages = [];
  mapWorkflowStages(blocks, (stage, group) => {
    stages.push(group ? { ...stage, parallel_group: group } : stage);
    return stage;
  });
  return stages;
}

function canStartSkillMention(text, index) {
  return index === 0 || !/[A-Za-z0-9._%+-]/.test(text[index - 1]);
}

function skillMention(input) {
  const end = input.selectionStart;
  if (end !== input.selectionEnd) return null;
  const match = /@([^\s@]*)$/.exec(input.value.slice(0, end));
  if (!match || !canStartSkillMention(input.value, match.index)) return null;
  return { start: match.index, end, query: match[1] };
}

function mentionedSkills(stage, localNames) {
  const instructions = stage.instructions || "";
  if (!instructions.includes("@")) return [];

  const names = new Map();
  for (const name of [...(stage.skills || []), ...localNames]) names.set(name.toLowerCase(), name);
  const longestFirst = [...names.keys()].sort((a, b) => b.length - a.length);
  const selected = new Set();
  for (const { index } of instructions.matchAll(/@/g)) {
    if (!canStartSkillMention(instructions, index)) continue;
    const rest = instructions.slice(index + 1).toLowerCase();
    const key = longestFirst.find((name) =>
      rest.startsWith(name) && !/^(?:[\w+-]|\.[\w-])/.test(rest.slice(name.length))
    );
    if (key) selected.add(names.get(key));
  }
  return [...selected];
}

function restoreSkillMentions(stage, localNames) {
  if (!stage.skills?.length) return stage;
  const present = new Set(mentionedSkills(stage, localNames).map((name) => name.toLowerCase()));
  const missing = [];
  for (const name of stage.skills) {
    const key = name.toLowerCase();
    if (!present.has(key)) {
      missing.push("@" + name);
      present.add(key);
    }
  }
  if (!missing.length) return stage;
  return { ...stage, instructions: [stage.instructions, ...missing].filter(Boolean).join(" ") };
}

function syncBlockSkills(blocks, localNames) {
  return mapWorkflowStages(blocks, (stage) => ({ ...stage, skills: mentionedSkills(stage, localNames) }));
}

function stageNumbers(blocks) {
  return new Map(workflowStages(blocks).map((stage, idx) => [stage.id, idx + 1]));
}

function blocksToSkillMarkdown(name, blocks, lang, legacyIds = false) {
  const numbers = stageNumbers(blocks);
  const tr = (zh, en) => (lang === "en" ? en : zh);
  const lines = [];
  lines.push(`# ${tr("工作流", "Workflow")}：${(name || tr("未命名工作流", "Untitled")).trim()}`);
  lines.push("");
  lines.push(
    tr(
      "请按以下流程，通过 `board(action: \"dispatch\", ...)` 依次派发各阶段执行：",
      "Follow this workflow and dispatch each stage via `board(action: \"dispatch\", ...)`:"
    )
  );
  lines.push("");

  const fmtStage = (s, prefix, parallel = false) => {
    const taskId = legacyIds ? s.id : `stage-${numbers.get(s.id)}`;
    const agent = s.agent || "inherit";
    const modelPart = s.model && s.model.trim() ? `, model: "${s.model.trim()}"` : "";
    lines.push(`${prefix}**${(s.name || s.id).trim()}** (\`task_id: "${taskId}"\`, \`agent: "${agent}"\`${modelPart})`);
    if (s.instructions && s.instructions.trim()) {
      lines.push(`   - ${tr("职责", "Role")}：${s.instructions.trim()}`);
    }
    if (s.skills?.length) {
      lines.push(`   - ${tr("本地 Skill", "Local skills")}：${s.skills.map((name) => "`" + name + "`").join("、")}`);
    }
    if (s.confirm && !parallel) {
      lines.push(
        `   - ${tr("人工确认：本阶段完成后，调用 `board(action: \"post\", ..., decision: {\"items\": [...]})` 在看板请主人确认，再继续下一步。", "Confirm: call `board(action: \"post\", ..., decision: {\"items\": [...]})` for owner approval on the board before continuing.")}`
      );
    }
  };

  const fmtStep = (step, prefix) => {
    if (step.type !== "parallel") return fmtStage(step, prefix);
    const lead = step.stages[0];
    const id = legacyIds ? lead.id : `stage-${numbers.get(lead.id)}`;
    lines.push(prefix + tr(
      `并行评审：每轮只派发 ${id} 一次。全组独立提交发现和证据（\`review\`）。收齐后由 ${id} 原会话核对一轮，提交唯一终稿，决定推进、打回或提交决策卡。`,
      `Parallel review: dispatch ${id} once per round. Members submit findings and evidence as \`review\`. After all drafts arrive, ${id} reconciles them once in the original session. Its final review advances, returns, or requests an owner decision.`));
    step.stages.forEach(s => fmtStage(s, "   - ", true));
    if (step.stages.some(s => s.confirm)) lines.push(tr("   - 终稿后请主人确认。", "   - Request owner approval after the final review."));
  };

  blocks.forEach((block, bIdx) => {
    const stepNo = bIdx + 1;
    if (block.type === "agent" || block.type === "parallel") {
      fmtStep(block.type === "parallel" ? block : block.stage, `${stepNo}. `);
      lines.push("");
    } else if (block.type === "loop") {
      const maxR = Math.max(1, Number(block.maxRounds || 3));
      const exitCond = (block.exitCondition || tr("评审通过", "Approved")).trim();
      const onLimitText =
        block.onLimit === "abort"
          ? tr("直接记录原因并终止本次工作流", "log the reason and stop this workflow")
          : tr("在看板发布 `decision` 决策卡停下等主人决定", "post a board `decision` card and pause for owner decision");
      lines.push(
        `### ${stepNo}. ${tr("循环", "Loop")}：${(block.name || tr("循环打磨", "Loop")).trim()}（${tr(`最多 ${maxR} 轮`, `max ${maxR} rounds`)}）`
      );
      lines.push(
        tr(
          `- 退出条件：满足「${exitCond}」（核心需求已覆盖且无明显新 bug）时即标 \`done\` 跳出循环，细枝末节或非阻塞建议仅记录不打回；仅当存在必须修改的核心问题或需主人拍板的分叉时才标 \`blocked\`（无分叉硬伤给出源码级修改路径由调度者发回**原会话**修改，需主人拍板的分叉直接在同次 \`board(post)\` 附带 \`decision\` 交主人决定）。`,
          `- Exit condition: mark \`done\` and leave loop once "${exitCond}" is met (core requirements satisfied with no clear new bugs; note minor suggestions without blocking); mark \`blocked\` only for must-fix core issues or forks needing owner decision (give codebase-verified fix paths for clear bugs so the orchestrator re-dispatches the **existing session**, or attach \`decision\` in the same \`board(post)\` when owner input is needed).`
        )
      );
      lines.push(
        `- ${tr("超限处理", "On limit")}：${tr(`满 ${maxR} 轮仍未通过时，${onLimitText}。`, `after ${maxR} rounds, ${onLimitText}.`)}`
      );
      (block.stages || []).forEach((s, k) => {
        fmtStep(s, `   ${k + 1}. `);
      });
      lines.push("");
    } else if (block.type === "branch") {
      lines.push(`### ${stepNo}. ${tr("分叉判断", "Branch")}：${(block.stage.name || block.stage.id).trim()}`);
      fmtStage(block.stage, "- ");
      lines.push(`- ${tr("分支规则", "Routing rules")}：`);
      (block.branches || []).forEach((br) => {
        const cond = (br.condition || tr("满足条件", "Condition")).trim();
        const target = (br.targetWorkflowName || br.targetWorkflowId || tr("对应子流程", "target workflow")).trim();
        lines.push(`  - ${tr(`若满足「${cond}」→ 改按「${target}」流程执行`, `If "${cond}" → switch to "${target}"`)}`);
      });
      lines.push(
        `  - ${tr(`若满足「${(block.defaultLabel || "常规主流程").trim()}」→ 继续下方主流程`, `Otherwise ("${(block.defaultLabel || "default").trim()}") → continue main flow`)}`
      );
      lines.push("");
    }
  });

  return lines.join("\n").trim();
}

function upgradeLegacyGeneratedSkill(raw) {
  const zhHead = "- 退出条件：仅当完全满足「";
  const zhTail =
    "」且无需修改时才标 `done` 跳出循环；只要评审/检查发现任何需修改、收窄或补充的问题，必须标 `blocked` 并列出修改清单，由调度者再次 `board(dispatch)` 循环第一步把意见发回**原会话**修改后再审。";
  const enHead = '- Exit condition: mark `done` and leave loop only when "';
  const enTail =
    '" holds with no further changes needed; otherwise mark `blocked` with a revision list so the orchestrator re-dispatches the first stage in its **existing session** before re-reviewing.';

  return String(raw || "")
    .split("\n")
    .map((line) => {
      const trimmed = line.trim();
      if (trimmed.startsWith(zhHead) && trimmed.endsWith(zhTail)) {
        const cond = trimmed.slice(zhHead.length, trimmed.length - zhTail.length);
        return `- 退出条件：满足「${cond}」（核心需求已覆盖且无明显新 bug）时即标 \`done\` 跳出循环，细枝末节或非阻塞建议仅记录不打回；仅当存在必须修改的核心问题或需主人拍板的分叉时才标 \`blocked\`（无分叉硬伤给出源码级修改路径由调度者发回**原会话**修改，需主人拍板的分叉直接在同次 \`board(post)\` 附带 \`decision\` 交主人决定）。`;
      }
      if (trimmed.startsWith(enHead) && trimmed.endsWith(enTail)) {
        const cond = trimmed.slice(enHead.length, trimmed.length - enTail.length);
        return `- Exit condition: mark \`done\` and leave loop once "${cond}" is met (core requirements satisfied with no clear new bugs; note minor suggestions without blocking); mark \`blocked\` only for must-fix core issues or forks needing owner decision (give codebase-verified fix paths for clear bugs so the orchestrator re-dispatches the **existing session**, or attach \`decision\` in the same \`board(post)\` when owner input is needed).`;
      }
      return line
        .replaceAll("调用 `ask_user` 停下等主人人工决定", "在看板发布 `decision` 决策卡停下等主人决定")
        .replaceAll("call `ask_user` and pause for owner decision", "post a board `decision` card and pause for owner decision")
        .replaceAll(
          "先调用 `ask_user` 请主人确认，再继续下一步。",
          '调用 `board(action: "post", ..., decision: {"items": [...]})` 在看板请主人确认，再继续下一步。'
        )
        .replaceAll(
          "call `ask_user` for owner approval before continuing.",
          'call `board(action: "post", ..., decision: {"items": [...]})` for owner approval on the board before continuing.'
        );
    })
    .join("\n");
}

function savedCustomSkill(workflow, initialBlocks) {
  const saved = workflow?.skill?.trim();
  if (!saved || !parseLayout(workflow.layout)?.blocks?.length) return saved || "";
  const blocks = initialBlocks || workflowToBlocks(workflow, "zh");
  const upgraded = upgradeLegacyGeneratedSkill(saved).trim();
  // Older canvas templates used their drag IDs or pre-decision loop phrasing in generated Markdown.
  const generated = ["zh", "en"].some((language) =>
    [false, true].some((legacy) => {
      const candidate = blocksToSkillMarkdown(workflow.name, blocks, language, legacy);
      return saved === candidate || upgraded === candidate;
    })
  );
  return generated ? "" : upgraded;
}

function blocksToPayload(id, name, blocks, lang, customSkill) {
  const flatStages = workflowStages(blocks).map((s) => ({
    name: (s.name || s.id).trim(),
    agent: s.agent || "inherit",
    model: s.model && s.model.trim() ? s.model.trim() : null,
    instructions: (s.instructions || "").trim(),
    skills: s.skills || [],
    confirm_before_next: Boolean(s.confirm),
    ...(s.parallel_group ? { parallel_group: s.parallel_group } : {}),
  }));
  const generated = blocksToSkillMarkdown(name, blocks, lang);
  const skill = customSkill && customSkill.trim() ? customSkill.trim() : generated;
  return {
    id,
    name: name.trim(),
    stages: flatStages,
    skill,
    layout: JSON.stringify({ blocks }),
  };
}

function ChevronSvg() {
  return (
    <svg width="12" height="12" viewBox="0 0 12 12" fill="none" aria-hidden="true">
      <path d="M3 4.5L6 7.5L9 4.5" stroke="#6b7280" strokeWidth="1.5" strokeLinecap="round" strokeLinejoin="round" />
    </svg>
  );
}

function CustomSelect({ value, options, onChange, placeholder }) {
  const [open, setOpen] = useState(false);
  const wrapRef = useRef(null);

  useEffect(() => {
    if (!open) return;
    const onDocDown = (e) => {
      if (wrapRef.current && !wrapRef.current.contains(e.target)) setOpen(false);
    };
    document.addEventListener("pointerdown", onDocDown);
    return () => document.removeEventListener("pointerdown", onDocDown);
  }, [open]);

  const current = options.find((o) => o.value === value);
  return (
    <div className="pwf-dd" ref={wrapRef}>
      <button type="button" className="pwf-dd-trigger" onClick={() => setOpen((v) => !v)}>
        <span className="pwf-dd-trigger-text">{current ? current.label : placeholder || value}</span>
        <ChevronSvg />
      </button>
      {open && (
        <div className="pwf-dd-menu" role="listbox">
          {options.map((opt) => (
            <button
              key={opt.value}
              type="button"
              className={`pwf-dd-opt${opt.value === value ? " is-selected" : ""}`}
              onClick={() => {
                setOpen(false);
                onChange(opt.value);
              }}
            >
              <span className="pwf-dd-trigger-text">{opt.label}</span>
              {opt.value === value && <span>✓</span>}
            </button>
          ))}
        </div>
      )}
    </div>
  );
}

function StageSkills({ stage, localSkills, tr, onChange }) {
  const [mention, setMention] = useState(null);
  const [active, setActive] = useState(0);
  const textarea = useRef(null);
  const menu = useRef(null);
  const matches = mention ? localSkills.filter(({ name }) => name.toLowerCase().includes(mention.query.toLowerCase())) : [];
  const mentionOpen = mention !== null && matches.length > 0;
  const activeIndex = Math.min(active, matches.length - 1);

  useEffect(() => {
    if (mentionOpen) menu.current?.scrollIntoView({ block: "nearest" });
  }, [mentionOpen]);

  function updateMention(input) {
    const next = skillMention(input);
    if (next?.query !== mention?.query || next?.start !== mention?.start) setActive(0);
    setMention(next);
  }

  function insertMention(name) {
    const input = textarea.current;
    const token = skillMention(input);
    if (!token) return;
    const text = input.value.slice(0, token.start) + "@" + name + " ";
    onChange({ instructions: text + input.value.slice(token.end) });
    setMention(null);
    requestAnimationFrame(() => {
      if (input.isConnected) input.setSelectionRange(text.length, text.length);
    });
  }

  function mentionKey(event) {
    if (!mentionOpen) return;
    if (event.nativeEvent.isComposing || event.nativeEvent.keyCode === 229) {
      if (event.key === "Escape") event.stopPropagation();
      return;
    }
    if (event.key === "Escape") setMention(null);
    else if (event.key === "Enter" || event.key === "Tab") insertMention(matches[activeIndex].name);
    else if (event.key === "ArrowDown" || event.key === "ArrowUp") {
      const next = (activeIndex + (event.key === "ArrowDown" ? 1 : -1) + matches.length) % matches.length;
      setActive(next);
      menu.current?.children[next]?.scrollIntoView({ block: "nearest" });
    } else return;
    event.preventDefault();
    event.stopPropagation();
  }

  return (
    <div className="pwf-field pwf-instructions-field" onKeyDown={mentionKey}>
      <label className="pwf-instructions-label" htmlFor="pwf-instructions">{tr("阶段职责说明", "Instructions")}</label>
      <textarea
        id="pwf-instructions"
        className="pwf-textarea pwf-instructions-textarea"
        ref={textarea}
        value={stage.instructions || ""}
        aria-autocomplete="list"
        aria-controls={mentionOpen ? "pwf-skill-matches" : undefined}
        aria-activedescendant={mentionOpen ? `pwf-mention-${activeIndex}` : undefined}
        placeholder={tr("写清楚阶段职责，输入 @ 引用本地 Skill…", "Describe the stage. Type @ to reference a local skill…")}
        onChange={(e) => { onChange({ instructions: e.target.value }); updateMention(e.target); }}
        onSelect={(e) => updateMention(e.target)}
        onBlur={() => setMention(null)}
      />
      {mentionOpen && (
        <div className="pwf-dd-menu pwf-mention-menu" id="pwf-skill-matches" role="listbox"
          aria-label={tr("本地 Skill", "Local skills")} ref={menu} onMouseDown={(e) => e.preventDefault()}>
          {matches.map(({ name, description }, idx) => (
            <button type="button" key={name} id={`pwf-mention-${idx}`} role="option" tabIndex={-1}
              className={`pwf-dd-opt pwf-skill-match${idx === activeIndex ? " is-selected" : ""}`}
              aria-selected={idx === activeIndex}
              onClick={() => insertMention(name)}>
              <strong>@{name}</strong>
              {description && <span className="pwf-skill-description">{description}</span>}
            </button>
          ))}
        </div>
      )}
    </div>
  );
}

function StageInspectorFields({ stage, hostModels, localSkills, lang, onChange }) {
  const tr = (zh, en) => (lang === "en" ? en : zh);
  const [customOpen, setCustomOpen] = useState(false);
  const curModels = modelsForHost(stage.agent, hostModels);
  const curVal = stage.model || "";
  const isKnown = !curVal || curModels.some((m) => m.id === curVal);

  const modelOptions = [
    { value: "", label: tr("跟随宿主默认", "Host default") },
    ...curModels.map((m) => ({ value: m.id, label: m.label })),
    { value: "__custom__", label: tr("自定义模型…", "Custom…") },
  ];

  return (
    <>
      <div className="pwf-meta-group">
        <div className="pwf-meta-row">
          <div className="pwf-field">
            <label>{tr("阶段名称", "Stage name")}</label>
            <input
              className="pwf-input"
              value={stage.name}
              onChange={(e) => onChange({ name: e.target.value })}
            />
          </div>
          <div className="pwf-field">
            <label>{tr("完成后", "After stage")}</label>
            <div className="pwf-seg full">
              <button
                type="button"
                className={!stage.confirm ? "is-active" : ""}
                onClick={() => onChange({ confirm: false })}
              >
                {tr("自动继续", "Auto")}
              </button>
              <button
                type="button"
                className={stage.confirm ? "is-active" : ""}
                onClick={() => onChange({ confirm: true })}
              >
                {tr("等我确认", "Confirm")}
              </button>
            </div>
          </div>
        </div>
        <div className="pwf-field">
          <label>{tr("Agent 宿主", "Host")}</label>
          <div className="pwf-seg full">
            {[
              ["inherit", tr("跟随", "Default")],
              ["agy", "AGY"],
              ["claude", "Claude"],
              ["codex", "Codex"],
              ["cursor", "Cursor"],
            ].map(([val, text]) => (
              <button
                key={val}
                type="button"
                className={(stage.agent || "inherit") === val ? "is-active" : ""}
                onClick={() => onChange({ agent: val, model: "" })}
              >
                {text}
              </button>
            ))}
          </div>
        </div>
        <div className="pwf-field">
          <label>{tr("模型", "Model")}</label>
          <CustomSelect
            value={customOpen || !isKnown ? "__custom__" : curVal}
            options={modelOptions}
            onChange={(val) => {
              if (val === "__custom__") {
                setCustomOpen(true);
              } else {
                setCustomOpen(false);
                onChange({ model: val });
              }
            }}
          />
        </div>
        {(customOpen || !isKnown) && (
          <div className="pwf-field">
            <label>{tr("自定义模型名", "Custom model")}</label>
            <input
              className="pwf-input"
              value={curVal}
              placeholder="model-id"
              onChange={(e) => onChange({ model: e.target.value })}
            />
          </div>
        )}
      </div>
      <StageSkills stage={stage} localSkills={localSkills} tr={tr} onChange={onChange} />
    </>
  );
}

function WorkflowCanvasApp({ workflow, allWorkflows, hostModels, localSkills = [], lang, onSave, onCancel }) {
  const tr = useCallback((zh, en) => (lang === "en" ? en : zh), [lang]);
  const initialBlocks = useMemo(() => workflowToBlocks(workflow, lang), [workflow, lang]);

  const [wfName, setWfName] = useState(workflow?.name || "");
  const [tab, setTab] = useState("canvas");
  const [sel, setSel] = useState(() => (initialBlocks[0] ? { blockId: initialBlocks[0].id } : null));
  const [customSkill, setCustomSkill] = useState(() => savedCustomSkill(workflow, initialBlocks));
  const localNames = useMemo(() => localSkills.map(({ name }) => name), [localSkills]);
  // Keep the original names in the draft so undo can restore an unavailable Skill.
  const [draftBlocks, setDraftBlocks] = useState(() =>
    mapWorkflowStages(initialBlocks, (stage) => restoreSkillMentions(stage, localNames))
  );
  // Any structural or stage edit on the canvas invalidates a stale custom Skill override so saving reflects the canvas.
  const setBlocks = useCallback((updater) => {
    setDraftBlocks((prev) => {
      const next = typeof updater === "function" ? updater(prev) : updater;
      if (next !== prev) setCustomSkill("");
      return next;
    });
  }, []);
  const blocks = useMemo(() => syncBlockSkills(draftBlocks, localNames), [draftBlocks, localNames]);
  const [saving, setSaving] = useState(false);
  const [saveErr, setSaveErr] = useState("");

  // Pointer-event Drag & Drop (works 100% natively in macOS WKWebView!)
  const [drag, setDrag] = useState(null);
  const [dropHit, setDropHit] = useState(null);
  const suppressClickRef = useRef(false);

  const otherWorkflows = useMemo(
    () => (Array.isArray(allWorkflows) ? allWorkflows.filter((w) => w.id !== workflow?.id) : []),
    [allWorkflows, workflow?.id]
  );

  const stageNumberMap = useMemo(() => stageNumbers(blocks), [blocks]);

  const createBlockByType = useCallback(
    (type) => {
      if (type === "parallel") {
        return { id: uid("parallel"), type, stages: [1, 2].map(n => makeStage(tr(`评审 ${n}`, `Reviewer ${n}`))) };
      }
      if (type === "loop") {
        const s1 = makeStage(tr("出方案", "Plan"), "claude", "opus", tr("理清改动范围与风险，把方案贴到黑板", "Write plan"));
        const s2 = makeStage(tr("方案 Review", "Plan Review"), "codex", "gpt-5.4", tr("审查方案完整性与边界", "Review plan"));
        return {
          id: uid("loop"),
          type: "loop",
          name: tr("方案打磨", "Plan Review Loop"),
          exitCondition: tr("核心方案满足原始需求，无明显新 bug", "Core plan satisfies original request with no clear new bugs"),
          maxRounds: 2,
          onLimit: "pause",
          stages: [s1, s2],
        };
      }
      if (type === "branch") {
        const firstOther = otherWorkflows[0];
        const stage = makeStage(tr("需求分诊", "Triage"), "agy", "", tr("判断任务类型并明确边界", "Classify request"));
        return {
          id: stage.id,
          type: "branch",
          stage,
          defaultLabel: tr("常规需求", "Standard flow"),
          branches: [
            {
              id: uid("br"),
              condition: tr("如果是 bugfix 或线上缺陷", "If bugfix"),
              targetWorkflowId: firstOther ? firstOther.id : "",
              targetWorkflowName: firstOther ? firstOther.name : tr("请先在「工作流」中新建目标工作流", "Create the target workflow in Workflows first"),
            },
          ],
        };
      }
      const stage = makeStage(tr("新阶段", "New Stage"));
      return { id: stage.id, type: "agent", stage };
    },
    [otherWorkflows, tr]
  );

  const insertPaletteBlock = useCallback(
    (type, atIndex = null) => {
      const block = createBlockByType(type);
      setBlocks((prev) => {
        if (atIndex !== null && atIndex >= 0 && atIndex <= prev.length) {
          const copy = prev.slice();
          copy.splice(atIndex, 0, block);
          return copy;
        }
        if (type === "branch" && !prev.some((b) => b.type === "branch")) {
          return [block, ...prev];
        }
        return [...prev, block];
      });
      setSel({ blockId: block.id });
    },
    [createBlockByType]
  );

  const updateBlock = useCallback((blockId, updater) => {
    setBlocks((prev) => prev.map((b) => (b.id === blockId ? updater(b) : b)));
  }, []);

  const deleteBlock = useCallback((blockId) => {
    setBlocks((prev) => {
      if (prev.length <= 1) return prev;
      const next = prev.filter((b) => b.id !== blockId);
      setSel(next[0] ? { blockId: next[0].id } : null);
      return next;
    });
  }, []);

  const addStageToLoop = useCallback(
    (loopId) => {
      const ns = makeStage(tr("复查", "Check"));
      updateBlock(loopId, (b) => ({ ...b, stages: [...(b.stages || []), ns] }));
      setSel({ blockId: loopId, stageId: ns.id });
    },
    [tr, updateBlock]
  );

  const addParallelToLoop = (loopId) => {
    const group = createBlockByType("parallel");
    updateBlock(loopId, b => ({ ...b, stages: [...b.stages, group] }));
    setSel({ blockId: loopId, stageId: group.id });
  };

  const deleteStageFromLoop = useCallback(
    (loopId, stageId) => {
      updateBlock(loopId, (b) => {
        const group = b.type === "parallel" ? b : b.stages?.find(s => s.type === "parallel" && s.stages.some(m => m.id === stageId));
        if (group) {
          if (group.stages.length <= 2) return b;
          const next = { ...group, stages: group.stages.filter(s => s.id !== stageId) };
          setSel({ blockId: b.id, stageId: group === b ? undefined : group.id });
          return group === b ? next : { ...b, stages: b.stages.map(s => s.id === group.id ? next : s) };
        }
        const nextStages = (b.stages || []).filter((s) => s.id !== stageId);
        if (nextStages.length === 0) return b;
        setSel({ blockId: loopId });
        return { ...b, stages: nextStages };
      });
    },
    [updateBlock]
  );

  const handleSave = useCallback(async () => {
    if (saving) return;
    if (!wfName.trim()) {
      setSaveErr(tr("请先填写工作流名称", "Please enter a workflow name"));
      return;
    }
    setSaveErr("");
    setSaving(true);
    try {
      const payload = blocksToPayload(workflow?.id || "", wfName, blocks, lang, customSkill);
      if (typeof onSave === "function") {
        await onSave(payload);
      }
    } catch (err) {
      setSaveErr(err?.message || String(err));
    } finally {
      setSaving(false);
    }
  }, [saving, wfName, workflow?.id, blocks, lang, customSkill, onSave, tr]);

  // Keyboard shortcuts: Delete/Backspace deletes selected node, Cmd/Ctrl+S saves, Escape closes
  useEffect(() => {
    const onKeyDown = (e) => {
      if (e.key === "Escape") {
        if (typeof onCancel === "function") onCancel();
        return;
      }
      if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "s") {
        e.preventDefault();
        void handleSave();
        return;
      }
      const tag = (e.target?.tagName || "").toLowerCase();
      if (tag === "input" || tag === "textarea" || tag === "select" || e.target?.isContentEditable) {
        return;
      }
      if ((e.key === "Backspace" || e.key === "Delete") && sel?.blockId) {
        e.preventDefault();
        if (sel.stageId) {
          deleteStageFromLoop(sel.blockId, sel.stageId);
        } else {
          deleteBlock(sel.blockId);
        }
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [onCancel, handleSave, sel, deleteBlock, deleteStageFromLoop]);

  // Mouse-event Drag & Drop tracking (100% reliable in macOS WKWebView — no pointercancel or HTML5 DnD bugs)
  const beginPointerDrag = (e, spec) => {
    if (e.button !== 0) return;
    e.preventDefault();
    e.stopPropagation();
    const startX = e.clientX;
    const startY = e.clientY;
    let active = false;

    const computeHit = (cx, cy) => {
      const els = document.elementsFromPoint(cx, cy);
      for (const el of els) {
        if (el.dataset?.dropLoopStage) {
          return {
            type: "loop-stage",
            loopId: el.dataset.dropLoopId,
            stageId: el.dataset.dropLoopStage,
            stageIndex: Number(el.dataset.dropStageIndex),
          };
        }
        if (el.dataset?.dropLoop) {
          return { type: "loop", loopId: el.dataset.dropLoop };
        }
        if (el.dataset?.dropBlock !== undefined) {
          return { type: "block", blockId: el.dataset.dropBlock, index: Number(el.dataset.dropIndex) };
        }
        if (el.dataset?.dropCanvas) {
          return { type: "canvas" };
        }
      }
      return null;
    };

    const cleanup = () => {
      window.removeEventListener("mousemove", onMove, true);
      window.removeEventListener("mouseup", onUp, true);
      window.removeEventListener("blur", onCancel);
    };

    const onCancel = () => {
      cleanup();
      setDrag(null);
      setDropHit(null);
      suppressClickRef.current = false;
    };

    const onMove = (ev) => {
      const dist = Math.hypot(ev.clientX - startX, ev.clientY - startY);
      if (!active && dist < 5) return;
      ev.preventDefault();
      active = true;
      suppressClickRef.current = true;
      setDrag({ ...spec, x: ev.clientX, y: ev.clientY });
      setDropHit(computeHit(ev.clientX, ev.clientY));
    };

    const onUp = (ev) => {
      cleanup();
      if (!active) return;
      const hit = computeHit(ev.clientX, ev.clientY);
      setDrag(null);
      setDropHit(null);
      setTimeout(() => {
        suppressClickRef.current = false;
      }, 0);
      if (!hit) return;

      if (hit.type === "loop-stage" && spec.kind === "loop-stage" && spec.blockId === hit.loopId) {
        updateBlock(hit.loopId, (b) => {
          const list = (b.stages || []).slice();
          const fromIdx = list.findIndex((s) => s.id === spec.stageId);
          if (fromIdx < 0 || fromIdx === hit.stageIndex) return b;
          const [item] = list.splice(fromIdx, 1);
          list.splice(hit.stageIndex, 0, item);
          return { ...b, stages: list };
        });
        return;
      }

      if (hit.type === "loop" || hit.type === "loop-stage") {
        const targetLoopId = hit.loopId;
        if (spec.kind === "palette" && spec.paletteType === "parallel") {
          addParallelToLoop(targetLoopId);
          return;
        }
        if (spec.kind === "palette" && spec.paletteType === "agent") {
          addStageToLoop(targetLoopId);
          return;
        }
        if (spec.kind === "block" && spec.blockId !== targetLoopId) {
          setBlocks((prev) => {
            const src = prev.find((b) => b.id === spec.blockId);
            if (!src || !["agent", "parallel"].includes(src.type) || prev.length <= 1) return prev;
            const next = prev
              .filter((b) => b.id !== src.id)
              .map((b) => (b.id === targetLoopId ? { ...b, stages: [...(b.stages || []), (src.stage || src)] } : b));
            setSel({ blockId: targetLoopId, stageId: (src.stage || src).id });
            return next;
          });
          return;
        }
      }

      if (hit.type === "block") {
        if (spec.kind === "palette") {
          insertPaletteBlock(spec.paletteType, hit.index);
        } else if (spec.kind === "block") {
          setBlocks((prev) => {
            const fromIdx = prev.findIndex((b) => b.id === spec.blockId);
            if (fromIdx < 0 || fromIdx === hit.index) return prev;
            const copy = prev.slice();
            const [item] = copy.splice(fromIdx, 1);
            copy.splice(hit.index, 0, item);
            return copy;
          });
        } else if (spec.kind === "loop-stage") {
          setBlocks((prev) => {
            const srcLoop = prev.find((b) => b.id === spec.blockId && b.type === "loop");
            if (!srcLoop || (srcLoop.stages || []).length <= 1) return prev;
            const moving = srcLoop.stages.find((s) => s.id === spec.stageId);
            if (!moving) return prev;
            const updated = prev.map((b) =>
              b.id === srcLoop.id ? { ...b, stages: b.stages.filter((s) => s.id !== moving.id) } : b
            );
            const newBlock = moving.type === "parallel" ? moving : { id: moving.id, type: "agent", stage: moving };
            updated.splice(hit.index, 0, newBlock);
            setSel({ blockId: newBlock.id });
            return updated;
          });
        }
        return;
      }

      if (hit.type === "canvas") {
        if (spec.kind === "palette") {
          insertPaletteBlock(spec.paletteType, null);
        } else if (spec.kind === "block") {
          setBlocks((prev) => {
            const fromIdx = prev.findIndex((b) => b.id === spec.blockId);
            if (fromIdx < 0) return prev;
            const copy = prev.slice();
            const [item] = copy.splice(fromIdx, 1);
            copy.push(item);
            return copy;
          });
        }
      }
    };

    window.addEventListener("mousemove", onMove, true);
    window.addEventListener("mouseup", onUp, true);
    window.addEventListener("blur", onCancel);
  };

  const generatedSkill = useMemo(() => blocksToSkillMarkdown(wfName, blocks, lang), [wfName, blocks, lang]);
  const effectiveSkill = customSkill || generatedSkill;

  const selectedBlock = sel ? blocks.find((b) => b.id === sel.blockId) || null : null;
  const selectedGroup = selectedBlock?.type === "parallel" ? selectedBlock :
    selectedBlock?.stages?.find(s => s.type === "parallel" && (s.id === sel.stageId || s.stages.some(m => m.id === sel.stageId)));
  const selectedLoopStage = (selectedGroup || selectedBlock)?.stages?.find(s => s.id === sel.stageId && s.type !== "parallel");
  const updateGroup = (change) => updateBlock(selectedBlock.id, b => b.type === "parallel" ? change(b) : {
    ...b, stages: b.stages.map(step => step.id === selectedGroup.id ? change(step) : step),
  });

  const renderParallel = (group, parent, index) => {
    const nested = parent.type === "loop";
    const select = (stageId) => setSel({ blockId: parent.id, stageId });
    return (
      <div className="pwf-parallel" data-drop-loop-id={nested ? parent.id : undefined}
        data-drop-loop-stage={nested ? group.id : undefined} data-drop-stage-index={index}>
        <button type="button" className="pwf-btn pwf-btn-sm"
          onMouseDown={e => beginPointerDrag(e, nested
            ? { kind: "loop-stage", blockId: parent.id, stageId: group.id, label: tr("并行评审", "Parallel review") }
            : { kind: "block", blockId: group.id, label: tr("并行评审", "Parallel review") })}
          onClick={e => { e.stopPropagation(); if (!suppressClickRef.current) select(nested ? group.id : undefined); }}>
          {tr("并行评审", "Parallel review")}
        </button>
        {group.stages.map((s, i) => (
          <button key={s.id} type="button" className={selectedLoopStage?.id === s.id ? "selected" : ""}
            onMouseDown={e => e.stopPropagation()} onClick={e => { e.stopPropagation(); select(s.id); }}>
            {stageNumberMap.get(s.id)} · {s.name} · {HOST_SHORT[s.agent]}{i === 0 && tr(" · 主笔", " · Lead reviewer")}
          </button>
        ))}
      </div>
    );
  };

  return (
    <div
      className="pwf-modal-backdrop"
      data-no-drag="1"
      onClick={(e) => {
        if (e.target === e.currentTarget && typeof onCancel === "function") onCancel();
      }}
    >
      <div className="pwf-modal" data-no-drag="1">
        <div className="pwf-topbar">
          <div className="pwf-topbar-left">
            <input
              className="pwf-name-input"
              value={wfName}
              placeholder={tr("工作流名称（如：常规开发流程）", "Workflow name")}
              onChange={(e) => {
                setWfName(e.target.value);
                setCustomSkill("");
                if (saveErr) setSaveErr("");
              }}
            />
            <div className="pwf-seg">
              <button type="button" className={tab === "canvas" ? "is-active" : ""} onClick={() => setTab("canvas")}>
                {tr("画布", "Canvas")}
              </button>
              <button type="button" className={tab === "skill" ? "is-active" : ""} onClick={() => setTab("skill")}>
                {tr("Skill 预览", "Skill")}
              </button>
            </div>
          </div>
          <div className="pwf-topbar-right">
            <button type="button" className="pwf-btn" onClick={onCancel} disabled={saving}>
              {tr("取消", "Cancel")}
            </button>
            <button type="button" className="pwf-btn pwf-btn-primary" onClick={() => void handleSave()} disabled={saving}>
              {saving ? tr("保存中…", "Saving…") : tr("保存工作流", "Save workflow")}
            </button>
          </div>
        </div>

        {saveErr && <div className="pwf-err-banner">{saveErr}</div>}

        <div className={`pwf-body${tab === "canvas" ? " is-canvas-wide" : ""}`}>
          {/* Left Column: Sleek Component Palette */}
          <aside className="pwf-palette">
            <div className="pwf-col-title">{tr("组件", "Elements")}</div>

            <div
              className="pwf-palette-item"
              onClick={() => {
                if (!suppressClickRef.current) insertPaletteBlock("agent");
              }}
              onMouseDown={(e) =>
                beginPointerDrag(e, { kind: "palette", paletteType: "agent", label: tr("Agent 节点", "Agent") })
              }
            >
              <div className="pwf-palette-ico">
                <svg width="14" height="14" viewBox="0 0 16 16" fill="none">
                  <circle cx="8" cy="8" r="5" stroke="currentColor" strokeWidth="1.7" />
                </svg>
              </div>
              <div className="pwf-palette-meta">
                <div className="pwf-palette-name">{tr("Agent 节点", "Agent")}</div>
                <div className="pwf-palette-sub">{tr("单阶段执行", "Single stage")}</div>
              </div>
            </div>

            <div
              className="pwf-palette-item"
              onClick={() => {
                if (!suppressClickRef.current) insertPaletteBlock("loop");
              }}
              onMouseDown={(e) =>
                beginPointerDrag(e, { kind: "palette", paletteType: "loop", label: tr("↻ 循环容器", "↻ Loop") })
              }
            >
              <div className="pwf-palette-ico loop">
                <svg width="14" height="14" viewBox="0 0 16 16" fill="none">
                  <path
                    d="M12.5 7.5A4.5 4.5 0 1 1 8 3.5h3m0 0L9.5 2M11 3.5L9.5 5"
                    stroke="currentColor"
                    strokeWidth="1.5"
                    strokeLinecap="round"
                    strokeLinejoin="round"
                  />
                </svg>
              </div>
              <div className="pwf-palette-meta">
                <div className="pwf-palette-name">{tr("循环容器", "Loop")}</div>
                <div className="pwf-palette-sub">{tr("按退出条件重跑", "Repeat until exit")}</div>
              </div>
            </div>

            <div
              className="pwf-palette-item"
              onClick={() => {
                if (!suppressClickRef.current) insertPaletteBlock("branch");
              }}
              onMouseDown={(e) =>
                beginPointerDrag(e, { kind: "palette", paletteType: "branch", label: tr("⑂ 分叉判断", "⑂ Branch") })
              }
            >
              <div className="pwf-palette-ico branch">
                <svg width="14" height="14" viewBox="0 0 16 16" fill="none">
                  <path
                    d="M4 3v10M4 8c0 2 3 2 5 2h3m0 0-1.8-1.8M12 10l-1.8 1.8"
                    stroke="currentColor"
                    strokeWidth="1.5"
                    strokeLinecap="round"
                    strokeLinejoin="round"
                  />
                </svg>
              </div>
              <div className="pwf-palette-meta">
                <div className="pwf-palette-name">{tr("分叉判断", "Branch")}</div>
                <div className="pwf-palette-sub">{tr("按条件切工作流", "Conditional route")}</div>
              </div>
            </div>

            <button type="button" className="pwf-palette-item"
              onClick={() => { if (!suppressClickRef.current) insertPaletteBlock("parallel"); }}
              onMouseDown={e => beginPointerDrag(e, { kind: "palette", paletteType: "parallel", label: tr("并行节点", "Parallel group") })}>
              <span className="pwf-palette-ico">∥</span>
              <span className="pwf-palette-name">{tr("并行节点", "Parallel group")}</span>
            </button>

            <div className="pwf-palette-tip">
              {tr("点击或拖拽到画布；选中后按 ", "Click or drag; press ")}
              <span className="pwf-kbd">⌫</span>
              {tr(" 删除，", " to delete, ")}
              <span className="pwf-kbd">⌘S</span>
              {tr(" 保存。", " to save.")}
            </div>
          </aside>

          {/* Center Column: Canvas or Skill Preview */}
          <section className="pwf-center">
            {tab === "canvas" ? (
              <div
                className={`pwf-canvas${dropHit?.type === "canvas" ? " is-drop-target" : ""}`}
                data-drop-canvas="1"
              >
                <div className="pwf-flow-row">
                  {blocks.map((block, bIdx) => (
                    <div
                      key={block.id}
                      className={`pwf-block-wrap${drag?.kind === "block" && drag.blockId === block.id ? " is-dragging" : ""}${dropHit?.type === "block" && dropHit.blockId === block.id ? " is-drop-before" : ""}`}
                      data-drop-block={block.id}
                      data-drop-index={bIdx}
                    >
                      {bIdx > 0 && <div className="pwf-conn" />}

                      {block.type === "agent" && (
                        <div
                          className={`pwf-agent-node${sel?.blockId === block.id ? " selected" : ""}`}
                          onClick={() => {
                            if (!suppressClickRef.current) setSel({ blockId: block.id });
                          }}
                          onMouseDown={(e) =>
                            beginPointerDrag(e, { kind: "block", blockId: block.id, label: block.stage.name })
                          }
                        >
                          <div className="pwf-circle">
                            <span className="pwf-idx">{stageNumberMap.get(block.stage.id)}</span>
                            {block.stage.confirm && <span className="pwf-gate">{tr("确认", "Gate")}</span>}
                            <span className="pwf-host">{HOST_SHORT[block.stage.agent] || "默"}</span>
                          </div>
                          <div className="pwf-label" title={block.stage.name}>{block.stage.name}</div>
                          <div className="pwf-model" title={block.stage.model || ""}>
                            {block.stage.model || tr("默认模型", "default")}
                          </div>
                        </div>
                      )}

                      {block.type === "parallel" && renderParallel(block, block)}

                      {block.type === "loop" && (
                        <div
                          className={`pwf-loop-box${sel?.blockId === block.id && !sel?.stageId ? " selected" : ""}${dropHit?.type === "loop" && dropHit.loopId === block.id ? " is-drop-inside" : ""}`}
                          data-drop-loop={block.id}
                          onClick={() => {
                            if (!suppressClickRef.current) setSel({ blockId: block.id });
                          }}
                          onMouseDown={(e) => {
                            if (e.target.closest(".pwf-agent-node, .pwf-loop-add")) return;
                            beginPointerDrag(e, { kind: "block", blockId: block.id, label: `↻ ${block.name}` });
                          }}
                        >
                          <div className="pwf-loop-head">
                            <span className="pwf-loop-title">↻ {block.name || tr("循环", "Loop")}</span>
                            <span className="pwf-loop-exit" title={block.exitCondition}>
                              ≤{block.maxRounds || 3}
                              {tr("轮", "x")}
                              {block.onLimit === "abort" ? tr("·超限终止", "·abort") : ""} ·{" "}
                              {block.exitCondition || tr("评审通过", "Approved")}
                            </span>
                          </div>
                          <div className="pwf-loop-inner">
                            {(block.stages || []).map((s, sIdx) => (
                              <React.Fragment key={s.id}>
                                {sIdx > 0 && <div className="pwf-conn" />}
                                {s.type === "parallel" ? renderParallel(s, block, sIdx) : <div
                                  className={`pwf-agent-node${sel?.blockId === block.id && sel?.stageId === s.id ? " selected" : ""}`}
                                  data-drop-loop-id={block.id}
                                  data-drop-loop-stage={s.id}
                                  data-drop-stage-index={sIdx}
                                  onClick={(e) => {
                                    e.stopPropagation();
                                    if (!suppressClickRef.current) setSel({ blockId: block.id, stageId: s.id });
                                  }}
                                  onMouseDown={(e) => {
                                    e.stopPropagation();
                                    beginPointerDrag(e, {
                                      kind: "loop-stage",
                                      blockId: block.id,
                                      stageId: s.id,
                                      label: s.name,
                                    });
                                  }}
                                >
                                  <div className="pwf-circle">
                                    <span className="pwf-idx">{stageNumberMap.get(s.id)}</span>
                                    {s.confirm && <span className="pwf-gate">{tr("确认", "Gate")}</span>}
                                    <span className="pwf-host">{HOST_SHORT[s.agent] || "默"}</span>
                                  </div>
                                  <div className="pwf-label" title={s.name}>{s.name}</div>
                                  <div className="pwf-model" title={s.model || ""}>
                                    {s.model || tr("默认模型", "default")}
                                  </div>
                                </div>}
                              </React.Fragment>
                            ))}
                            <button
                              type="button"
                              className="pwf-loop-add"
                              title={tr("在循环框内添加阶段", "Add stage inside loop")}
                              onClick={(e) => {
                                e.stopPropagation();
                                addStageToLoop(block.id);
                              }}
                            >
                              +
                            </button>
                          </div>
                        </div>
                      )}

                      {block.type === "branch" && (
                        <div className="pwf-branch-stack">
                          <div
                            className={`pwf-branch-card${sel?.blockId === block.id ? " selected" : ""}`}
                            onClick={() => {
                              if (!suppressClickRef.current) setSel({ blockId: block.id });
                            }}
                            onMouseDown={(e) =>
                              beginPointerDrag(e, { kind: "block", blockId: block.id, label: `⑂ ${block.stage.name}` })
                            }
                          >
                            <div className="pwf-branch-head">
                              <span className="pwf-branch-title">
                                {stageNumberMap.get(block.stage.id)}. {block.stage.name}
                              </span>
                              <span className="pwf-host-pill">{HOST_SHORT[block.stage.agent] || "默"}</span>
                            </div>
                            <div className="pwf-port-list">
                              <div className="pwf-port-row">
                                <span className="pwf-port-text">{block.defaultLabel || tr("常规主流程", "Default")}</span>
                                <span className="pwf-port-dot" />
                              </div>
                              {(block.branches || []).map((br) => (
                                <div key={br.id} className="pwf-port-row blue">
                                  <span className="pwf-port-text">{br.condition || tr("条件分支", "Branch")}</span>
                                  <span className="pwf-port-dot" />
                                </div>
                              ))}
                            </div>
                          </div>
                          {(block.branches || []).length > 0 && (
                            <div className="pwf-branch-jumps">
                              {(block.branches || []).map((br) => (
                                <div key={br.id} className="pwf-jump-pill" title={br.targetWorkflowName || br.targetWorkflowId}>
                                  <span>↪</span>
                                  <span>{br.targetWorkflowName || br.targetWorkflowId || tr("未选目标工作流", "No target")}</span>
                                </div>
                              ))}
                            </div>
                          )}
                        </div>
                      )}
                    </div>
                  ))}
                </div>
              </div>
            ) : (
              <div className="pwf-skill-wrap">
                <textarea
                  className="pwf-skill-editor"
                  value={effectiveSkill}
                  onChange={(e) => setCustomSkill(e.target.value)}
                  spellCheck={false}
                />
                <div className="pwf-skill-bar">
                  <span>
                    {customSkill
                      ? tr("已手动微调 Skill（保存时以这里为准）", "Custom Skill edited")
                      : tr("由画布自动生成的 Skill，发起任务时交由后台按需唤醒执行", "Auto-generated Skill Markdown")}
                  </span>
                  {customSkill && (
                    <button type="button" className="pwf-btn pwf-btn-sm" onClick={() => setCustomSkill("")}>
                      {tr("按画布重新生成", "Reset to canvas")}
                    </button>
                  )}
                </div>
              </div>
            )}
          </section>

          {/* Right Column: Current Node Inspector */}
          <aside className={`pwf-inspector${selectedBlock?.type === "branch" ? " is-branch" : ""}`}>
            <div className="pwf-col-title">{tr("当前节点配置", "Selected node")}</div>

            {selectedBlock?.type === "agent" && (
              <>
                <div className="pwf-insp-head">
                  <span className="pwf-insp-title">
                    Agent {stageNumberMap.get(selectedBlock.stage.id)}：{selectedBlock.stage.name}
                  </span>
                  {blocks.length > 1 && (
                    <button
                      type="button"
                      className="pwf-btn pwf-btn-sm pwf-btn-danger"
                      onClick={() => deleteBlock(selectedBlock.id)}
                    >
                      {tr("删除", "Delete")}
                    </button>
                  )}
                </div>
                <StageInspectorFields
                  stage={selectedBlock.stage}
                  key={selectedBlock.stage.id}
                  localSkills={localSkills}
                  hostModels={hostModels}
                  lang={lang}
                  onChange={(patch) =>
                    updateBlock(selectedBlock.id, (b) => ({ ...b, stage: { ...b.stage, ...patch } }))
                  }
                />
              </>
            )}

            {selectedBlock?.type === "loop" && !selectedLoopStage && !selectedGroup && (
              <>
                <div className="pwf-insp-head">
                  <span className="pwf-insp-title">↻ {selectedBlock.name}</span>
                  {blocks.length > 1 && (
                    <button
                      type="button"
                      className="pwf-btn pwf-btn-sm pwf-btn-danger"
                      onClick={() => deleteBlock(selectedBlock.id)}
                    >
                      {tr("删除", "Delete")}
                    </button>
                  )}
                </div>
                <div className="pwf-field">
                  <label>{tr("循环名称", "Loop name")}</label>
                  <input
                    className="pwf-input"
                    value={selectedBlock.name || ""}
                    onChange={(e) => updateBlock(selectedBlock.id, (b) => ({ ...b, name: e.target.value }))}
                  />
                </div>
                <div className="pwf-field">
                  <label>{tr("循环退出条件（满足即跳出循环）", "Exit condition")}</label>
                  <textarea
                    className="pwf-textarea"
                    value={selectedBlock.exitCondition || ""}
                    placeholder={tr("例如：核心方案满足原始需求，无明显新 bug", "e.g. Core plan approved with no clear bugs")}
                    onChange={(e) => updateBlock(selectedBlock.id, (b) => ({ ...b, exitCondition: e.target.value }))}
                  />
                </div>
                <div className="pwf-field">
                  <label>{tr("最多循环轮次", "Max rounds")}</label>
                  <input
                    className="pwf-input"
                    type="number"
                    min={1}
                    max={10}
                    value={selectedBlock.maxRounds || 3}
                    onChange={(e) =>
                      updateBlock(selectedBlock.id, (b) => ({ ...b, maxRounds: Math.max(1, Number(e.target.value) || 1) }))
                    }
                  />
                </div>
                <div className="pwf-field">
                  <label>{tr("超限仍未通过时", "When limit reached")}</label>
                  <CustomSelect
                    value={selectedBlock.onLimit || "pause"}
                    options={[
                      { value: "pause", label: tr("停下等我人工处理", "Pause for me") },
                      { value: "abort", label: tr("直接终止本次工作流", "Abort workflow") },
                    ]}
                    onChange={(val) => updateBlock(selectedBlock.id, (b) => ({ ...b, onLimit: val }))}
                  />
                </div>
                <button type="button" className="pwf-btn" onClick={() => addStageToLoop(selectedBlock.id)}>
                  {tr("+ 在循环框内添加阶段", "+ Add stage in loop")}
                </button>
                <button type="button" className="pwf-btn" onClick={() => addParallelToLoop(selectedBlock.id)}>
                  {tr("+ 并行节点", "+ Parallel group")}
                </button>
              </>
            )}

            {selectedGroup && (
              <>
                <p>{tr("汇总主笔", "Lead reviewer")} · {selectedGroup.stages[0].name}
                  <br />{tr("每轮收齐初稿后，主笔在原会话核对并提交一份终稿。", "After all drafts arrive, the lead reviewer submits one final review in the original session.")}</p>
                <button type="button" className="pwf-btn" onClick={() => {
                  const stage = makeStage(tr("评审", "Reviewer"));
                  updateGroup(group => ({ ...group, stages: [...group.stages, stage] }));
                  setSel({ blockId: selectedBlock.id, stageId: stage.id });
                }}>{tr("+ 并行 Agent", "+ Parallel agent")}</button>
                {!selectedLoopStage && (selectedBlock === selectedGroup ? blocks : selectedBlock.stages).length > 1 && (
                  <button type="button" className="pwf-btn pwf-btn-danger" onClick={() =>
                    selectedBlock === selectedGroup ? deleteBlock(selectedBlock.id) : deleteStageFromLoop(selectedBlock.id, selectedGroup.id)
                  }>{tr("删除并行组", "Remove group")}</button>
                )}
              </>
            )}

            {selectedLoopStage && (
              <>
                <div className="pwf-insp-head">
                  <span className="pwf-insp-title">
                    Agent {stageNumberMap.get(selectedLoopStage.id)}：{selectedLoopStage.name}
                  </span>
                  <div className="pwf-insp-actions">
                    <button type="button" className="pwf-btn pwf-btn-sm" onClick={() => setSel({ blockId: selectedBlock.id })}>
                      {selectedBlock.type === "parallel" ? tr("并行组", "Group") : tr("循环设置", "Loop")}
                    </button>
                    {(selectedGroup ? selectedGroup.stages.length > 2 : selectedBlock.stages.length > 1) && (
                      <button
                        type="button"
                        className="pwf-btn pwf-btn-sm pwf-btn-danger"
                        onClick={() => deleteStageFromLoop(selectedBlock.id, selectedLoopStage.id)}
                      >
                        {tr("移除", "Remove")}
                      </button>
                    )}
                  </div>
                </div>
                <StageInspectorFields
                  stage={selectedLoopStage}
                  key={selectedLoopStage.id}
                  localSkills={localSkills}
                  hostModels={hostModels}
                  lang={lang}
                  onChange={(patch) =>
                    updateBlock(selectedBlock.id, b => mapWorkflowStages([b], s => s.id === selectedLoopStage.id ? { ...s, ...patch } : s)[0])
                  }
                />
              </>
            )}

            {selectedBlock?.type === "branch" && (
              <>
                <div className="pwf-insp-head">
                  <span className="pwf-insp-title">⑂ {selectedBlock.stage.name}</span>
                  {blocks.length > 1 && (
                    <button
                      type="button"
                      className="pwf-btn pwf-btn-sm pwf-btn-danger"
                      onClick={() => deleteBlock(selectedBlock.id)}
                    >
                      {tr("删除", "Delete")}
                    </button>
                  )}
                </div>
                <StageInspectorFields
                  stage={selectedBlock.stage}
                  key={selectedBlock.stage.id}
                  localSkills={localSkills}
                  hostModels={hostModels}
                  lang={lang}
                  onChange={(patch) =>
                    updateBlock(selectedBlock.id, (b) => ({ ...b, stage: { ...b.stage, ...patch } }))
                  }
                />
                <div className="pwf-field">
                  <label>{tr("默认出口（继续右侧主流程）", "Default branch label")}</label>
                  <input
                    className="pwf-input"
                    value={selectedBlock.defaultLabel || ""}
                    placeholder={tr("例如：常规需求", "e.g. Standard flow")}
                    onChange={(e) => updateBlock(selectedBlock.id, (b) => ({ ...b, defaultLabel: e.target.value }))}
                  />
                </div>
                <div className="pwf-branch-editor-list">
                  {(selectedBlock.branches || []).map((br, idx) => (
                    <div key={br.id} className="pwf-branch-editor-card">
                      <div className="pwf-branch-editor-top">
                        <span>{tr(`条件分支 ${idx + 1}`, `Branch ${idx + 1}`)}</span>
                        <button
                          type="button"
                          className="pwf-btn pwf-btn-sm pwf-btn-danger"
                          onClick={() =>
                            updateBlock(selectedBlock.id, (b) => ({
                              ...b,
                              branches: (b.branches || []).filter((x) => x.id !== br.id),
                            }))
                          }
                        >
                          ×
                        </button>
                      </div>
                      <input
                        className="pwf-input"
                        value={br.condition || ""}
                        placeholder={tr("例如：如果是 bugfix 或线上缺陷", "Condition")}
                        onChange={(e) =>
                          updateBlock(selectedBlock.id, (b) => ({
                            ...b,
                            branches: (b.branches || []).map((x) => (x.id === br.id ? { ...x, condition: e.target.value } : x)),
                          }))
                        }
                      />
                      {otherWorkflows.length > 0 ? (
                        <CustomSelect
                          value={br.targetWorkflowId || ""}
                          options={[
                            { value: "", label: tr("选择转入的目标工作流…", "Select target workflow…") },
                            ...otherWorkflows.map((w) => ({ value: w.id, label: `↪ ${w.name}` })),
                          ]}
                          onChange={(val) => {
                            const chosen = otherWorkflows.find((w) => w.id === val);
                            updateBlock(selectedBlock.id, (b) => ({
                              ...b,
                              branches: (b.branches || []).map((x) =>
                                x.id === br.id
                                  ? {
                                      ...x,
                                      targetWorkflowId: val,
                                      targetWorkflowName: chosen ? chosen.name : val,
                                    }
                                  : x
                              ),
                            }));
                          }}
                        />
                      ) : (
                        <input
                          className="pwf-input"
                          value={br.targetWorkflowId || ""}
                          placeholder={tr("输入目标工作流名称", "Target workflow name")}
                          onChange={(e) =>
                            updateBlock(selectedBlock.id, (b) => ({
                              ...b,
                              branches: (b.branches || []).map((x) =>
                                x.id === br.id
                                  ? { ...x, targetWorkflowId: e.target.value, targetWorkflowName: e.target.value }
                                  : x
                              ),
                            }))
                          }
                        />
                      )}
                    </div>
                  ))}
                </div>
                <button
                  type="button"
                  className="pwf-btn"
                  onClick={() => {
                    const firstOther = otherWorkflows[0];
                    updateBlock(selectedBlock.id, (b) => ({
                      ...b,
                      branches: [
                        ...(b.branches || []),
                        {
                          id: uid("br"),
                          condition: tr("满足条件时", "When condition matches"),
                          targetWorkflowId: firstOther ? firstOther.id : "",
                          targetWorkflowName: firstOther ? firstOther.name : "",
                        },
                      ],
                    }));
                  }}
                >
                  {tr("+ 添加分支出口", "+ Add branch")}
                </button>
              </>
            )}
          </aside>
        </div>

        {drag && (
          <div className="pwf-drag-ghost" style={{ left: drag.x, top: drag.y }}>
            {drag.label}
          </div>
        )}
      </div>
    </div>
  );
}

const roots = new WeakMap();

export function mount(container, props) {
  if (!container) return;
  let root = roots.get(container);
  if (!root) {
    root = createRoot(container);
    roots.set(container, root);
  }
  root.render(<WorkflowCanvasApp {...props} />);
}

export function unmount(container) {
  if (!container) return;
  const root = roots.get(container);
  if (root) {
    root.unmount();
    roots.delete(container);
  }
}

export { blocksToSkillMarkdown, savedCustomSkill, blocksToPayload, workflowToBlocks };

if (typeof window !== "undefined") {
  window.PeerlyWorkflowCanvas = { mount, unmount, blocksToSkillMarkdown, savedCustomSkill, blocksToPayload, workflowToBlocks };
}
