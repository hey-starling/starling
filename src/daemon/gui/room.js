"use strict";

const roomT = (zh, en) => (globalThis.peerlyI18n?.isEn() ? en : zh);

const ROOM_PEERLY_BLUE = "#3A86F0";
const ROOM_VIEW_W = 608;
const ROOM_VIEW_H = 556;
const ROOM_FOCUS_CENTER = { x: 304, y: 244 };
const ROOM_CLOUD_MACHINE = "grok-cloud";
const isCloudMachine = (machine) => machine === ROOM_CLOUD_MACHINE;
const roomCssEscape = (value) =>
  typeof CSS !== "undefined" && typeof CSS.escape === "function"
    ? CSS.escape(value)
    : String(value).replace(/["\\]/g, "\\$&");

function extractInviteToken(raw) {
  const text = String(raw ?? "").trim();
  if (!text) return "";
  const urlMatch = text.match(/https?:\/\/[^\s<>'"）】」]+/i);
  if (urlMatch) {
    return urlMatch[0].replace(/[.,;!?。，；！？]+$/, "");
  }
  const ticketMatch = text.match(/\b(?:rn1-[A-Za-z0-9_-]+|tincan1[A-Za-z0-9_-]+)\b/);
  if (ticketMatch) return ticketMatch[0];
  return text;
}

function inviteOwnerFromError(message) {
  const text = String(message ?? "");
  const match = text.match(/this invite is for ([a-z0-9-]+)'s own machines/i);
  return match ? match[1] : null;
}

function parseRoomError(error) {
  const raw = String(error?.message || error || roomT("操作未完成", "Action did not complete"));
  const owner = inviteOwnerFromError(raw);
  if (owner) {
    return {
      text: roomT(
        `这是 ${owner} 的个人设备邀请码，仅限以 ${owner} 身份加入。`,
        `This personal invite code belongs to ${owner} and can only be used as ${owner}.`,
      ),
      owner,
      kind: "personal_owner",
    };
  }
  if (raw.includes("is already in this team")) {
    return {
      text: roomT(
        "房间里已经有人使用了这个账号名。如果是你本人，请切换为「这是我的另一台电脑」；否则请换一个称呼或自定义账号名。",
        'Someone in the room already uses this account name. If that is you, switch to "This is another Mac of mine"; otherwise choose a different display name or custom account.',
      ),
      kind: "name_taken",
    };
  }
  if (raw.includes("same_account_needs_owner")) {
    return {
      text: roomT(
        "这个账号名已绑定认证身份，请让你的另一台在线电脑通过个人邀请码添加这台设备。",
        "This account name is bound to a verified identity. Add this device using a personal invite code from your other online computer.",
      ),
      kind: "same_account",
    };
  }
  if (raw.includes("that's not an invite")) {
    return {
      text: roomT(
        "这不是有效的房间邀请链接或邀请码，请重新复制后粘贴。",
        "That is not a valid room invite link or code. Copy and paste it again.",
      ),
      kind: "invalid_invite",
    };
  }
  if (raw.includes("expired or was removed")) {
    return {
      text: roomT(
        "该邀请链接已过期或已失效，请向队友获取新的链接。",
        "This invite link has expired or been revoked. Ask a teammate for a new link.",
      ),
      kind: "expired_invite",
    };
  }
  if (raw.includes("already in team")) {
    return {
      text: roomT(
        "当前设备已经在其他房间中，请先离开当前房间后再加入。",
        "This device is already in another room. Leave your current room before joining.",
      ),
      kind: "already_in_team",
    };
  }
  if (raw.includes("no teammate is online")) {
    return {
      text: roomT(
        "当前没有其他成员在线接收离开通知。可以等队友上线后再试，或选择强制离开。",
        "No other teammate is online to receive your leave notice. Wait until someone is online, or force leave.",
      ),
      kind: "leave_offline",
    };
  }
  if (raw.includes("need letters or digits")) {
    return {
      text: roomT(
        "请填写包含有效字符的房间名称和你的称呼。",
        "Enter a room name and display name with letters or digits.",
      ),
      kind: "invalid_name",
    };
  }
  return { text: raw, kind: "generic" };
}

function formatAgo(ms, now = Date.now()) {
  if (!ms || ms <= 0) return roomT("离线", "Offline");
  const diffSec = Math.max(0, Math.floor((now - ms) / 1000));
  if (diffSec < 60) return roomT("刚刚离线", "Offline just now");
  const mins = Math.floor(diffSec / 60);
  if (mins < 60) return roomT(`${mins} 分钟前离线`, `Offline ${mins}m ago`);
  const hours = Math.floor(mins / 60);
  if (hours < 24) return roomT(`${hours} 小时前离线`, `Offline ${hours}h ago`);
  const days = Math.floor(hours / 24);
  if (days === 1) return roomT("昨天离线", "Offline yesterday");
  return roomT(`${days} 天前离线`, `Offline ${days}d ago`);
}

function formatMachineMeta(machine, now = Date.now()) {
  if (machine.is_me) return `${machine.machine} · ${roomT("本机", "This Mac")}`;
  if (machine.online) {
    const link =
      machine.link === "direct"
        ? roomT("直连", "Direct")
        : machine.link === "relay"
          ? roomT("中继", "Relay")
          : roomT("在线", "Online");
    const rtt =
      typeof machine.rtt_ms === "number" ? ` ${machine.rtt_ms}ms` : "";
    return `${machine.machine} · ${link}${rtt}`;
  }
  return `${machine.machine} · ${formatAgo(machine.last_seen, now)}`;
}

function formatMemberDeviceInfo(sortedMachines, now = Date.now()) {
  if (!sortedMachines.length) return "";
  const cloud = sortedMachines.find((m) => isCloudMachine(m.machine));
  const devices = sortedMachines.filter((m) => !isCloudMachine(m.machine));
  const cloudName = roomT("Grok 云端", "Grok Cloud");
  if (!cloud) {
    let info = formatMachineMeta(devices[0], now);
    if (devices.length > 1) {
      info += roomT(` · 共 ${devices.length} 台设备`, ` · ${devices.length} devices`);
    }
    return info;
  }
  if (!devices.length) {
    return cloud.online
      ? cloudName
      : `${cloudName} · ${formatAgo(cloud.last_seen, now)}`;
  }
  const primary = devices[0];
  const cloudLabel = cloud.online ? cloudName : roomT("Grok 云端离线", "Grok Cloud offline");
  if (primary.is_me) {
    const localLabel =
      devices.length > 1
        ? roomT(`本机等 ${devices.length} 台设备`, `This Mac + ${devices.length - 1} more`)
        : roomT("本机", "This Mac");
    return `${localLabel} · ${cloudLabel}`;
  }
  if (primary.online) {
    let info = formatMachineMeta(primary, now);
    if (devices.length > 1) {
      info += roomT(` · 共 ${devices.length} 台设备`, ` · ${devices.length} devices`);
    }
    return `${info} · ${cloudLabel}`;
  }
  if (cloud.online) {
    return `${cloudName} · ${formatMachineMeta(primary, now)}`;
  }
  return `${formatMachineMeta(primary, now)} · ${cloudLabel}`;
}

function buildGrokDisplayNames(grokReceivers) {
  const names = new Map();
  if (!Array.isArray(grokReceivers) || !grokReceivers.length) return names;
  const labelOf = (r) => {
    const label = String(r?.project_name ?? "").trim() || String(r?.agent_name ?? "").trim();
    return label && label.toLowerCase() !== "grok" ? label : "";
  };
  const counts = new Map();
  for (const r of grokReceivers) {
    const label = labelOf(r);
    if (!label) continue;
    counts.set(label, (counts.get(label) || 0) + 1);
  }
  for (const r of grokReceivers) {
    const slug = String(r?.project ?? "").trim();
    const label = labelOf(r);
    if (!slug || !label) continue;
    if (counts.get(label) === 1) names.set(slug, label);
  }
  return names;
}

function estimateLabelWidth(text) {
  let width = 0;
  for (const ch of String(text ?? "")) {
    width += /[\u2e80-\u9fff\uf900-\ufaff\ufe30-\ufe4f\uff00-\uffef]/.test(ch)
      ? 13
      : 7.8;
  }
  return width;
}

function truncatePillLabel(text, maxWidth) {
  const raw = String(text ?? "");
  if (estimateLabelWidth(raw) <= maxWidth) return raw;
  let out = "";
  let used = 0;
  for (const ch of raw) {
    const w = /[\u2e80-\u9fff\uf900-\ufaff\ufe30-\ufe4f\uff00-\uffef]/.test(ch)
      ? 13
      : 7.8;
    if (used + w + 10 > maxWidth) break;
    out += ch;
    used += w;
  }
  return out ? `${out}…` : raw.slice(0, 1);
}

function shortAvatarLabel(nick, person, isMe) {
  if (isMe) return roomT("我", "Me");
  const source = (nick || person || "?").trim();
  if (!source) return "?";
  // Keep up to 2 CJK chars or 2 ASCII initials/chars so it fits cleanly inside the circle.
  if (/[\u3400-\u9fff]/.test(source)) {
    return Array.from(source).slice(-2).join("");
  }
  const parts = source.split(/[-_\s]+/).filter(Boolean);
  if (parts.length >= 2) {
    return (parts[0][0] + parts[1][0]).toUpperCase();
  }
  return source.slice(0, 2);
}

function formatAgentName(agent) {
  if (agent === "claude-code" || agent === "claude") return "Claude Code";
  if (agent === "codex") return "Codex";
  if (agent === "agy") return "AGY";
  if (agent === "cursor") return "Cursor";
  return agent || "Agent";
}

function cleanDoingSummary(doing, status) {
  const cleaned = String(doing ?? "")
    .replace(/\s*·\s*no session online$/i, "")
    .replace(/\s*·\s*\d+\s+sessions?\s+online$/i, "")
    .replace(/^no session online$/i, "")
    .replace(/^\d+\s+sessions?\s+online$/i, "")
    .trim();
  if (cleaned) return cleaned;
  return status === "offline"
    ? roomT("当前设备离线，上线后可接收消息。", "This device is offline and can receive messages once online.")
    : roomT("暂无项目说明。", "No project description.");
}

function syncClampedToggle(text, button, expanded) {
  if (!text || !button) return false;
  if (expanded) {
    button.hidden = false;
    return true;
  }
  button.hidden = true;
  const overflow = text.scrollHeight > text.clientHeight + 1;
  button.hidden = !overflow;
  return overflow;
}

function formatProjectStatusSummary(project) {
  if (project.status === "offline") {
    return { text: roomT("设备离线", "Device offline"), tone: "offline" };
  }
  const sessions = Array.isArray(project.sessions) ? project.sessions : [];
  if (!sessions.length) {
    if (project.sessionCount > 0) {
      return {
        text: roomT(
          `${project.sessionCount} 个会话在线`,
          `${project.sessionCount} session${project.sessionCount === 1 ? "" : "s"} online`,
        ),
        tone: project.status === "busy" ? "busy" : "idle",
      };
    }
    return { text: roomT("暂无运行中的会话", "No active sessions"), tone: "idle" };
  }

  const order = { busy: 0, live: 1, idle: 2 };
  const groups = new Map();
  for (const s of sessions) {
    const status = s.status === "busy" ? "busy" : s.status === "live" ? "live" : "idle";
    const key = `${status}|${s.agent}`;
    const existing = groups.get(key);
    if (existing) existing.count += 1;
    else groups.set(key, { agent: s.agent, status, count: 1 });
  }
  const sorted = [...groups.values()].sort(
    (a, b) => order[a.status] - order[b.status] || a.agent.localeCompare(b.agent),
  );
  const parts = sorted.map(({ agent, status, count }) => {
    const verb =
      status === "busy"
        ? roomT("忙碌中", "busy")
        : status === "live"
          ? roomT("在线", "online")
          : roomT("空闲", "idle");
    return count > 1
      ? roomT(`${count} 个 ${agent} ${verb}`, `${count} ${agent} ${verb}`)
      : `${agent} ${verb}`;
  });
  return {
    text: parts.join(" · "),
    tone: sorted.some((g) => g.status === "busy") ? "busy" : "idle",
  };
}

function localPathForProject(projectName, localProjects) {
  if (!Array.isArray(localProjects)) return null;
  const hit = localProjects.find((p) => {
    const name =
      p.name ||
      String(p.path || "")
        .split(/[\\/]/)
        .filter(Boolean)
        .slice(-1)[0];
    return name === projectName;
  });
  return hit ? hit.path : null;
}

function buildRoomModel(directory, { displayName = null, localProjects = [], grokReceivers = [], now = Date.now() } = {}) {
  const team = directory?.team || null;
  const mePerson = directory?.person || "";
  const meMachine = directory?.machine || "";
  const machines = Array.isArray(directory?.machines) ? directory.machines : [];
  const sessions = Array.isArray(directory?.sessions) ? directory.sessions : [];
  const grokNames = buildGrokDisplayNames(grokReceivers);

  if (!team) {
    return {
      hasTeam: false,
      teamName: "",
      person: mePerson,
      machine: meMachine,
      nickname: displayName?.name || "",
      inviteLine: "",
      members: [],
      onlineCount: 0,
      totalCount: 0,
    };
  }

  const byPerson = new Map();
  for (const m of machines) {
    let entry = byPerson.get(m.person);
    if (!entry) {
      entry = {
        id: m.person,
        person: m.person,
        nick: "",
        isMe: m.person === mePerson || Boolean(m.is_me),
        machines: [],
        projects: [],
      };
      byPerson.set(m.person, entry);
    }
    if (m.is_me) entry.isMe = true;
    entry.machines.push(m);
  }

  // Ensure current machine is always represented when in a team.
  if (mePerson && !byPerson.has(mePerson)) {
    byPerson.set(mePerson, {
      id: mePerson,
      person: mePerson,
      nick: "",
      isMe: true,
      machines: [{ person: mePerson, machine: meMachine, is_me: true, online: true }],
      projects: [],
    });
  }

  const projectRows = sessions.filter(
    (s) => s.agent === "project" || typeof s.sessions === "number",
  );
  const seenProj = new Set();

  for (const row of projectRows) {
    let entry = byPerson.get(row.person);
    if (!entry) {
      entry = {
        id: row.person,
        person: row.person,
        nick: "",
        isMe: row.person === mePerson,
        machines: [{ person: row.person, machine: row.machine, is_me: row.person === mePerson, online: row.status !== "offline" }],
        projects: [],
      };
      byPerson.set(row.person, entry);
    }
    if (row.person_name && !entry.nick) entry.nick = row.person_name;

    const projId = `${row.person}/${row.machine}/${row.name}`;
    if (seenProj.has(projId)) continue;
    seenProj.add(projId);

    const machineInfo = entry.machines.find((x) => x.machine === row.machine);
    const machineOnline = machineInfo ? Boolean(machineInfo.is_me || machineInfo.online) : row.status !== "offline";
    const status = !machineOnline || row.status === "offline"
      ? "offline"
      : row.status === "busy"
        ? "busy"
        : "idle";
    const rowMembers = Array.isArray(row.members)
      ? row.members.map((item) => ({
          name: item.name,
          agent: formatAgentName(item.agent),
          status: item.status || "live",
        }))
      : [];

    const isCloud =
      isCloudMachine(row.machine) ||
      (Array.isArray(row.members) && row.members.some((item) => item.agent === "grok"));
    const projectDisplayName =
      String(row.project_name ?? "").trim() ||
      (entry.isMe && isCloud ? grokNames.get(row.name) : "") ||
      row.name;

    entry.projects.push({
      id: projId,
      name: row.name,
      displayName: projectDisplayName,
      isCloud,
      address: row.address.startsWith("@") ? row.address : `@${row.address}`,
      device: isCloud
        ? machineOnline ? roomT("Grok 云端", "Grok Cloud") : roomT("Grok 云端 · 离线", "Grok Cloud · Offline")
        : machineOnline ? row.machine : `${row.machine} · ${roomT("离线", "Offline")}`,
      doing: cleanDoingSummary(row.doing, status),
      status,
      sessions: rowMembers,
      sessionCount: typeof row.sessions === "number" ? row.sessions : rowMembers.length,
      localPath: entry.isMe && !isCloud ? localPathForProject(row.name, localProjects) : null,
    });
  }

  // Fill in self nickname from display_name even if no projects registered yet.
  if (mePerson && byPerson.has(mePerson) && displayName?.name) {
    byPerson.get(mePerson).nick = displayName.name;
  }

  const members = [...byPerson.values()].map((entry) => {
    const sortedMachines = [...entry.machines].sort((a, b) => {
      if (a.is_me !== b.is_me) return a.is_me ? -1 : 1;
      if (a.online !== b.online) return a.online ? -1 : 1;
      return a.machine.localeCompare(b.machine);
    });
    const online = sortedMachines.some((m) => m.is_me || m.online);
    const deviceInfo = formatMemberDeviceInfo(sortedMachines, now);
    entry.projects.sort((a, b) => {
      const rank = (s) => (s === "busy" ? 0 : s === "idle" ? 1 : 2);
      if (rank(a.status) !== rank(b.status)) return rank(a.status) - rank(b.status);
      return a.name.localeCompare(b.name);
    });
    const busy = online && entry.projects.some((p) => p.status === "busy");
    return {
      id: entry.id,
      person: entry.person,
      nick: entry.nick,
      displayName: entry.nick || entry.person,
      short: shortAvatarLabel(entry.nick, entry.person, entry.isMe),
      isMe: entry.isMe,
      online,
      busy,
      deviceInfo,
      projects: entry.projects,
    };
  });

  // Stable peer-equal ordering: online first, then alphabetical by person id.
  // Never artificially forces "me" into a hub slot.
  members.sort((a, b) => {
    if (a.online !== b.online) return a.online ? -1 : 1;
    return a.person.localeCompare(b.person);
  });

  return {
    hasTeam: true,
    teamName: team,
    person: mePerson,
    machine: meMachine,
    nickname: displayName?.name || byPerson.get(mePerson)?.nick || "",
    inviteLine: directory?.invite_line || "",
    members,
    onlineCount: members.filter((m) => m.online).length,
    totalCount: members.length,
  };
}

function visibleCanvasMembers(members, expandedMemberId) {
  if (members.length <= 8) {
    return { canvas: members, foldedOffline: [] };
  }
  const foldedOffline = members.filter((m) => !m.online);
  const online = members.filter((m) => m.online);
  const expandedOffline = expandedMemberId
    ? foldedOffline.find((m) => m.id === expandedMemberId)
    : null;
  return {
    canvas: expandedOffline ? [...online, expandedOffline] : online,
    foldedOffline,
  };
}

function computeConstellationLayout(members, width = ROOM_VIEW_W, height = ROOM_VIEW_H) {
  const positions = {};
  const n = members.length;
  if (!n) return positions;

  // Curated peer-equal presets for common team sizes (1..8), normalized to 608x556.
  const presets = {
    1: [[0.5, 0.45]],
    2: [[0.34, 0.44], [0.66, 0.50]],
    3: [[0.28, 0.35], [0.72, 0.34], [0.50, 0.67]],
    4: [[0.26, 0.33], [0.73, 0.31], [0.30, 0.67], [0.74, 0.65]],
    5: [[0.28, 0.33], [0.69, 0.31], [0.44, 0.65], [0.76, 0.64], [0.18, 0.67]],
    6: [[0.24, 0.30], [0.52, 0.25], [0.78, 0.33], [0.22, 0.66], [0.50, 0.70], [0.76, 0.66]],
    7: [[0.24, 0.29], [0.52, 0.24], [0.79, 0.31], [0.19, 0.57], [0.47, 0.52], [0.75, 0.60], [0.36, 0.78]],
    8: [[0.24, 0.27], [0.52, 0.23], [0.79, 0.29], [0.19, 0.53], [0.46, 0.50], [0.73, 0.53], [0.35, 0.76], [0.64, 0.77]],
  };

  if (presets[n]) {
    members.forEach((m, index) => {
      const [rx, ry] = presets[n][index];
      positions[m.id] = { x: Math.round(rx * width), y: Math.round(ry * height) };
    });
    return positions;
  }

  // Larger online sets (>8): organic staggered rows within safe canvas bounds.
  const padX = 76;
  const topY = 122;
  const bottomY = height - 86;
  const cols = Math.ceil(Math.sqrt(n * 1.25));
  const rows = Math.ceil(n / cols);
  const spanX = Math.max(1, width - padX * 2);
  const spanY = Math.max(1, bottomY - topY);

  members.forEach((m, index) => {
    const row = Math.floor(index / cols);
    const col = index % cols;
    const rowCount = row === rows - 1 ? n - row * cols : cols;
    const stepX = rowCount > 1 ? spanX / (rowCount - 1) : 0;
    const baseX = rowCount > 1 ? padX + col * stepX : width / 2;
    const jitterX = row % 2 === 1 && rowCount < cols ? 0 : ((index * 17) % 15) - 7;
    const baseY = rows > 1 ? topY + (row / (rows - 1)) * spanY : height / 2;
    const jitterY = ((index * 23) % 17) - 8;
    positions[m.id] = {
      x: Math.round(Math.max(padX, Math.min(width - padX, baseX + jitterX))),
      y: Math.round(Math.max(topY, Math.min(bottomY, baseY + jitterY))),
    };
  });
  return positions;
}

function computeConstellationEdges(members, positions) {
  const online = members.filter((m) => m.online && positions[m.id]);
  if (online.length < 2) return [];
  const k = Math.min(2, online.length - 1);
  const seen = new Set();
  const edges = [];

  for (const m of online) {
    const p1 = positions[m.id];
    const nearest = online
      .filter((other) => other.id !== m.id)
      .map((other) => ({
        other,
        dist: Math.hypot(positions[other.id].x - p1.x, positions[other.id].y - p1.y),
      }))
      .sort((a, b) => a.dist - b.dist || a.other.id.localeCompare(b.other.id))
      .slice(0, k);
    for (const { other } of nearest) {
      const key = m.id < other.id ? `${m.id}|${other.id}` : `${other.id}|${m.id}`;
      if (!seen.has(key)) {
        seen.add(key);
        edges.push([m, other]);
      }
    }
  }
  return edges;
}

function satelliteOffsets(projects) {
  const n = projects.length;
  if (n === 1) return [{ dx: 162, dy: 0 }];
  if (n === 2) return [{ dx: -162, dy: -14 }, { dx: 162, dy: -14 }];
  if (n === 3) return [{ dx: -162, dy: -60 }, { dx: 162, dy: -60 }, { dx: 0, dy: 122 }];
  return projects.map((_, index) => {
    const angle = -Math.PI * 0.75 + (index / n) * Math.PI * 2;
    return {
      dx: Math.cos(angle) * 168,
      dy: Math.sin(angle) * 112,
    };
  });
}

function hexPoints(cx, cy, radius) {
  return Array.from({ length: 6 }, (_, index) => {
    const angle = (Math.PI / 3) * index - Math.PI / 6;
    return `${(cx + radius * Math.cos(angle)).toFixed(1)},${(cy + radius * Math.sin(angle)).toFixed(1)}`;
  }).join(" ");
}

function matchesRoomSearch(member, query) {
  const q = String(query ?? "").trim().toLowerCase();
  if (!q) return true;
  return (
    (member.nick || "").toLowerCase().includes(q) ||
    member.person.toLowerCase().includes(q) ||
    member.projects.some(
      (p) =>
        p.name.toLowerCase().includes(q) ||
        (p.displayName || "").toLowerCase().includes(q),
    )
  );
}

function createRoomClient({
  call,
  getLocalProjects = () => [],
  getGrokReceivers = () => [],
  onView = () => {},
}) {
  let directory = null;
  let displayName = null;
  let loaded = false;
  let busy = false;
  let error = "";
  let generation = 0;

  function view() {
    const model = buildRoomModel(directory, {
      displayName,
      localProjects: getLocalProjects(),
      grokReceivers: getGrokReceivers(),
    });
    return {
      ...model,
      loaded,
      busy,
      error,
    };
  }

  const notify = (reason) => onView(view(), reason);

  function sync() {
    if (!loaded && !directory) return;
    notify("sync");
  }

  async function refresh() {
    if (busy) return;
    const version = ++generation;
    try {
      const [whoResult, nameResult] = await Promise.all([
        call("who", { all: true, recent: true }),
        call("display_name", {}).catch(() => null),
      ]);
      if (version !== generation) return;
      directory = whoResult;
      if (nameResult) displayName = nameResult;
      loaded = true;
      error = "";
      notify("load");
    } catch (failure) {
      if (version !== generation) return;
      error = failure?.message || String(failure);
      notify("error");
    }
  }

  async function createTeam({ name, person, written, relay }) {
    busy = true;
    error = "";
    notify("busy");
    try {
      const args = { name: name.trim(), person: person.trim() };
      if (written && written.trim()) args.written = written.trim();
      if (relay && relay.trim()) args.relay = relay.trim();
      return await call("create_team", args);
    } finally {
      busy = false;
      notify("create");
    }
  }

  async function joinTeam({ ticket, person, written }) {
    busy = true;
    error = "";
    notify("busy");
    try {
      const cleaned = extractInviteToken(ticket);
      const args = { ticket: cleaned, person: person.trim() };
      if (written && written.trim()) args.written = written.trim();
      return await call("join", args);
    } finally {
      busy = false;
      notify("join");
    }
  }

  async function getLink(rotate = false) {
    return call("link", { new: Boolean(rotate) });
  }

  async function createPersonalInvite(hours = 24) {
    return call("invite", { me: true, hours });
  }

  async function updateNickname(name) {
    const res = await call("display_name", { name: String(name ?? "").trim() });
    displayName = res;
    await refresh();
    return res;
  }

  async function leaveTeam(force = false) {
    busy = true;
    error = "";
    notify("busy");
    try {
      return await call("leave", { force: Boolean(force) });
    } finally {
      busy = false;
      notify("leave");
    }
  }

  return {
    view,
    refresh,
    sync,
    createTeam,
    joinTeam,
    getLink,
    createPersonalInvite,
    updateNickname,
    leaveTeam,
  };
}

function mountRoom({
  call,
  esc,
  toast,
  nativeBridge,
  getLocalProjects,
  getGrokReceivers = () => [],
  confirm,
  openModal,
  closeModal,
  onEnter,
  onLeave,
  onOpenProject,
  onRegisterProject,
  onStateChange = () => {},
}) {
  const navButton = document.querySelector("#room-nav");
  const pane = document.querySelector("#room-content");
  const reducedMotion =
    typeof matchMedia === "function"
      ? matchMedia("(prefers-reduced-motion: reduce)")
      : { matches: false };

  let visible = false;
  let pollTimer = null;
  let rafId = null;
  let reconnectTimer = null;
  let reconnecting = false;
  let currentView = null;

  const ui = {
    expandedMemberId: null,
    selectedProjectId: null,
    inviteOpen: false,
    inviteLoading: false,
    inviteUrl: "",
    inviteError: "",
    personalCode: "",
    moreOpen: false,
    offlineMenuOpen: false,
    searchOpen: false,
    searchQuery: "",
    roomTab: "join",
    joinSubMode: "teammate",
    ticketInput: "",
    teamNameInput: "",
    personInput: "",
    personTouched: false,
    customAccount: "",
    showAccountEdit: false,
    relayInput: "",
    formError: "",
    formOwnerHint: null,
    submitting: false,
    descExpanded: false,
    dismissedRegisterNudge: false,
  };

  let layoutPositions = {};
  let layoutEdges = [];
  let anim = {};
  let constellationAlpha = 1;
  let svgMounted = false;
  let lastGraphSignature = "";

  const client = createRoomClient({
    call,
    getLocalProjects,
    getGrokReceivers,
    onView(view, reason) {
      currentView = view;
      if (!ui.personTouched && !ui.personInput) {
        ui.personInput = view.nickname || view.person || "";
      }
      if (!view.inviteLine && ui.inviteUrl && !view.hasTeam) {
        ui.inviteUrl = "";
      } else if (view.inviteLine && !ui.inviteUrl) {
        ui.inviteUrl = extractInviteToken(view.inviteLine);
      }
      renderSidebar(view);
      onStateChange(view, reason);
      if (visible) renderPane(view, reason);
    },
  });

  function renderSidebar(view) {
    if (!navButton) return;
    navButton.disabled = !view.loaded && !view.hasTeam;
    if (visible) navButton.setAttribute("aria-current", "page");
    else navButton.removeAttribute("aria-current");

    if (!view.loaded && !view.hasTeam) {
      navButton.innerHTML = `
        <span class="room-nav-main">
          <span class="room-dot room-dot-idle" aria-hidden="true"></span>
          <span class="room-nav-copy">
            <span class="room-nav-title">${roomT("房间", "Room")}</span>
            <span class="room-nav-sub">${roomT("正在读取…", "Loading…")}</span>
          </span>
        </span>
        <svg class="icon room-nav-chevron" viewBox="0 0 24 24" aria-hidden="true"><path d="m9 6 6 6-6 6"/></svg>`;
      return;
    }

    if (!view.hasTeam) {
      navButton.innerHTML = `
        <span class="room-nav-main">
          <span class="room-dot room-dot-unjoined" aria-hidden="true"></span>
          <span class="room-nav-copy">
            <span class="room-nav-title">${roomT("未加入房间", "Not in a Room")}</span>
            <span class="room-nav-sub">${roomT("点击加入或创建", "Click to join or create")}</span>
          </span>
        </span>
        <svg class="icon room-nav-chevron" viewBox="0 0 24 24" aria-hidden="true"><path d="m9 6 6 6-6 6"/></svg>`;
      return;
    }

    navButton.innerHTML = `
      <span class="room-nav-main">
        <span class="room-dot room-dot-online" aria-hidden="true"></span>
        <span class="room-nav-copy">
          <span class="room-nav-title">${esc(view.teamName)}</span>
          <span class="room-nav-sub">${roomT(`${view.onlineCount} 人在线`, `${view.onlineCount} online`)}</span>
        </span>
      </span>
      <svg class="icon room-nav-chevron" viewBox="0 0 24 24" aria-hidden="true"><path d="m9 6 6 6-6 6"/></svg>`;
  }

  function stopRaf() {
    if (rafId != null) {
      cancelAnimationFrame(rafId);
      rafId = null;
    }
  }

  function startRaf() {
    if (rafId != null || !visible || !currentView?.hasTeam) return;
    rafId = requestAnimationFrame(tick);
  }

  function ensureAnim(list) {
    for (const m of list) {
      const pos = layoutPositions[m.id] || ROOM_FOCUS_CENTER;
      if (!anim[m.id]) {
        anim[m.id] = { x: pos.x, y: pos.y, op: m.online ? 1 : 0.72, bloom: 0 };
      }
    }
  }

  function buildStableSvgDom(view) {
    const edgesLayer = pane.querySelector("#room-layer-edges");
    const nodesLayer = pane.querySelector("#room-layer-nodes");
    const satEdgesLayer = pane.querySelector("#room-layer-sat-edges");
    const satsLayer = pane.querySelector("#room-layer-sats");
    if (!edgesLayer || !nodesLayer || !satEdgesLayer || !satsLayer) return;

    const { canvas } = visibleCanvasMembers(view.members, ui.expandedMemberId);
    layoutPositions = computeConstellationLayout(canvas, ROOM_VIEW_W, ROOM_VIEW_H);
    layoutEdges = computeConstellationEdges(canvas, layoutPositions);
    ensureAnim(canvas);

    edgesLayer.innerHTML = layoutEdges
      .map(([m1, m2], idx) => {
        const p1 = layoutPositions[m1.id];
        const p2 = layoutPositions[m2.id];
        return `<line data-room-edge="${idx}" x1="${p1.x}" y1="${p1.y}" x2="${p2.x}" y2="${p2.y}" stroke="#cfd6e2" stroke-width="1.25" stroke-opacity="0.62" />`;
      })
      .join("");

    const rBase = canvas.length >= 8 ? 20 : 22;
    nodesLayer.innerHTML = canvas
      .map((m) => {
        const a = anim[m.id];
        const label = m.isMe ? roomT(`${m.displayName}（我）`, `${m.displayName} (Me)`) : m.displayName;
        const subText = m.online
          ? roomT(`${m.projects.length} 个项目`, `${m.projects.length} project${m.projects.length === 1 ? "" : "s"}`)
          : roomT("离线", "Offline");
        if (m.isMe) {
          return `<g class="room-node-hit" data-room-member="${esc(m.id)}" transform="translate(${a.x.toFixed(1)}, ${a.y.toFixed(1)})" opacity="${a.op.toFixed(2)}">
            ${m.busy && !reducedMotion.matches ? `<circle cx="0" cy="0" r="${rBase}" fill="none" stroke="#202124" class="room-sonar-ring" />` : ""}
            <polygon points="${hexPoints(0, 0, rBase + 5)}" fill="none" stroke="${ROOM_PEERLY_BLUE}" stroke-width="1.6" stroke-opacity="0.45" class="room-hover-halo" />
            <polygon points="${hexPoints(0, 0, rBase)}" fill="#202124" stroke="#202124" stroke-width="2.5" stroke-linejoin="round" />
            <rect x="${(-rBase * 0.26).toFixed(1)}" y="${(-rBase * 0.3).toFixed(1)}" width="${(rBase * 0.16).toFixed(1)}" height="${(rBase * 0.6).toFixed(1)}" rx="2" fill="#F5F3EE" />
            <rect x="${(rBase * 0.1).toFixed(1)}" y="${(-rBase * 0.3).toFixed(1)}" width="${(rBase * 0.16).toFixed(1)}" height="${(rBase * 0.6).toFixed(1)}" rx="2" fill="#F5F3EE" />
            <text y="${rBase + 16}" text-anchor="middle" font-size="12" font-weight="600" fill="#202124">${esc(label)}</text>
            <text data-room-sub="${esc(m.id)}" y="${rBase + 29}" text-anchor="middle" font-size="10.5" fill="#6c727c">${esc(subText)}</text>
          </g>`;
        }
        return `<g class="room-node-hit" data-room-member="${esc(m.id)}" transform="translate(${a.x.toFixed(1)}, ${a.y.toFixed(1)})" opacity="${a.op.toFixed(2)}">
          ${m.busy && !reducedMotion.matches ? `<circle cx="0" cy="0" r="${rBase}" fill="none" stroke="${ROOM_PEERLY_BLUE}" class="room-sonar-ring" />` : ""}
          <circle cx="0" cy="0" r="${rBase + 5}" fill="none" stroke="${ROOM_PEERLY_BLUE}" stroke-width="1.5" stroke-opacity="0.35" class="room-hover-halo" />
          <circle data-room-ring="${esc(m.id)}" cx="0" cy="0" r="${rBase}" fill="${m.online ? "#ffffff" : "#f7f8fa"}" stroke="${m.online ? "#d0d5de" : "#dcdfe6"}" stroke-width="1.4"${!m.online ? ' stroke-dasharray="3 3"' : ""} />
          <circle cx="0" cy="0" r="${rBase - 3.5}" fill="${m.online ? "#f3f5f8" : "#f5f6f8"}" />
          <text text-anchor="middle" y="4.5" font-size="12" font-weight="600" fill="${m.online ? "#202124" : "#8c919b"}">${esc(m.short)}</text>
          <circle cx="${(rBase * 0.72).toFixed(1)}" cy="${(rBase * 0.72).toFixed(1)}" r="3.8" fill="${m.busy ? ROOM_PEERLY_BLUE : m.online ? "#246344" : "#c5cad3"}" stroke="#ffffff" stroke-width="1.6" />
          <text y="${rBase + 16}" text-anchor="middle" font-size="12" font-weight="600" fill="${m.online ? "#202124" : "#7c828d"}">${esc(label)}</text>
          <text data-room-sub="${esc(m.id)}" y="${rBase + 29}" text-anchor="middle" font-size="10.5" fill="#6c727c">${esc(subText)}</text>
        </g>`;
      })
      .join("");

    rebuildSatellites(view);
  }

  function rebuildSatellites(view) {
    const satEdgesLayer = pane.querySelector("#room-layer-sat-edges");
    const satsLayer = pane.querySelector("#room-layer-sats");
    if (!satEdgesLayer || !satsLayer) return;

    const expanded = ui.expandedMemberId
      ? view.members.find((m) => m.id === ui.expandedMemberId)
      : null;
    if (!expanded) {
      satEdgesLayer.innerHTML = "";
      satsLayer.innerHTML = "";
      return;
    }

    satEdgesLayer.innerHTML = expanded.projects
      .map((p) => {
        const isSel = ui.selectedProjectId === p.id;
        const isOff = p.status === "offline";
        return `<path data-room-sat-edge="${esc(p.id)}" d="" fill="none" stroke="${isSel ? "#202124" : "#c4cbd6"}" stroke-width="${isSel ? 1.8 : 1.3}"${isOff ? ' stroke-dasharray="3 3"' : ""} />`;
      })
      .join("");

    satsLayer.innerHTML = expanded.projects
      .map((p) => {
        const isSel = ui.selectedProjectId === p.id;
        const isOff = p.status === "offline";
        const isBusy = p.status === "busy";
        const cloudOffset = p.isCloud ? 18 : 0;
        const maxLabelW = 240 - 38 - cloudOffset;
        const label = truncatePillLabel(p.displayName || p.name, maxLabelW);
        const pw = Math.max(
          112,
          Math.min(240, Math.ceil(estimateLabelWidth(label)) + 38 + cloudOffset),
        );
        const cloudIcon = p.isCloud
          ? `<g transform="translate(${(-pw / 2 + 23).toFixed(1)}, -7)">
              <path d="M3.6 10.8h6.8a2.3 2.3 0 0 0 .3-4.58A3.4 3.4 0 0 0 4.2 5.2a2.6 2.6 0 0 0-.6 5.6Z" fill="none" stroke="${isOff ? "#9aa0aa" : "#6c727c"}" stroke-width="1.25" stroke-linejoin="round" />
            </g>`
          : "";
        return `<g class="room-node-hit" data-room-proj="${esc(p.id)}" transform="translate(${ROOM_FOCUS_CENTER.x}, ${ROOM_FOCUS_CENTER.y}) scale(0.7)" opacity="0">
          <rect class="room-sat-pill" x="${(-pw / 2).toFixed(1)}" y="-17" width="${pw.toFixed(1)}" height="34" rx="17" fill="#ffffff" stroke="${isSel ? "#202124" : isOff ? "#dcdfe6" : "#d0d6e0"}" stroke-width="${isSel ? 1.8 : 1.2}" />
          <circle cx="${(-pw / 2 + 14).toFixed(1)}" cy="0" r="3.4" fill="${isBusy ? ROOM_PEERLY_BLUE : isOff ? "#c5cad3" : "#246344"}" />
          ${cloudIcon}
          <text x="${(-pw / 2 + 25 + cloudOffset).toFixed(1)}" y="4.5" font-size="12.5" font-weight="600" fill="${isOff ? "#7c828d" : "#202124"}">${esc(label)}</text>
        </g>`;
      })
      .join("");
  }

  function applyGraphFrame(now) {
    if (!currentView?.hasTeam) return;
    const { canvas } = visibleCanvasMembers(currentView.members, ui.expandedMemberId);
    ensureAnim(canvas);
    const eid = ui.expandedMemberId;
    const instant = reducedMotion.matches;
    const tSec = (now || performance.now()) / 1000;

    const targetConstAlpha = eid ? 0 : ui.searchQuery.trim() ? 0.2 : 1;
    constellationAlpha = instant
      ? targetConstAlpha
      : constellationAlpha + (targetConstAlpha - constellationAlpha) * 0.2;
    if (Math.abs(targetConstAlpha - constellationAlpha) < 0.005) {
      constellationAlpha = targetConstAlpha;
    }

    const edgesLayer = pane.querySelector("#room-layer-edges");
    if (edgesLayer) edgesLayer.setAttribute("opacity", constellationAlpha.toFixed(3));

    const beadsLayer = pane.querySelector("#room-layer-beads");
    if (beadsLayer) {
      if (!instant && constellationAlpha > 0.04 && layoutEdges.length) {
        let html = "";
        layoutEdges.forEach(([m1, m2], idx) => {
          const p1 = layoutPositions[m1.id];
          const p2 = layoutPositions[m2.id];
          if (!p1 || !p2) return;
          const phase = (tSec * (0.2 + (idx % 3) * 0.04) + idx * 0.31) % 1;
          const t = idx % 2 === 0 ? phase : 1 - phase;
          const bx = p1.x + (p2.x - p1.x) * t;
          const by = p1.y + (p2.y - p1.y) * t;
          html += `<circle cx="${bx.toFixed(1)}" cy="${by.toFixed(1)}" r="2" fill="${ROOM_PEERLY_BLUE}" opacity="${(0.56 * constellationAlpha).toFixed(2)}" />`;
        });
        beadsLayer.innerHTML = html;
      } else if (beadsLayer.innerHTML) {
        beadsLayer.innerHTML = "";
      }
    }

    for (const m of canvas) {
      const a = anim[m.id];
      const home = layoutPositions[m.id] || ROOM_FOCUS_CENTER;
      const isExp = eid === m.id;
      const match = matchesRoomSearch(m, ui.searchQuery);
      const tx = isExp ? ROOM_FOCUS_CENTER.x : home.x;
      const ty = isExp ? ROOM_FOCUS_CENTER.y : home.y;
      const top = eid ? (isExp ? 1 : 0) : match ? (m.online ? 1 : 0.72) : 0.18;
      const tbloom = isExp ? 1 : 0;

      if (instant) {
        a.x = tx;
        a.y = ty;
        a.op = top;
        a.bloom = tbloom;
      } else {
        a.x += (tx - a.x) * 0.18;
        a.y += (ty - a.y) * 0.18;
        a.op += (top - a.op) * 0.22;
        a.bloom += (tbloom - a.bloom) * 0.18;
        if (Math.abs(top - a.op) < 0.005) a.op = top;
        if (Math.abs(tbloom - a.bloom) < 0.005) a.bloom = tbloom;
      }

      const node = pane.querySelector(`[data-room-member="${roomCssEscape(m.id)}"]`);
      if (node) {
        const scale = isExp ? 1 + 0.12 * a.bloom : 1;
        node.setAttribute(
          "transform",
          `translate(${a.x.toFixed(1)}, ${a.y.toFixed(1)}) scale(${scale.toFixed(3)})`,
        );
        node.setAttribute("opacity", a.op.toFixed(3));
        node.classList.toggle("room-node-hidden", a.op < 0.1);
        const ring = node.querySelector(`[data-room-ring="${roomCssEscape(m.id)}"]`);
        if (ring) {
          ring.setAttribute("stroke", isExp ? "#202124" : m.online ? "#d0d5de" : "#dcdfe6");
          ring.setAttribute("stroke-width", isExp ? "2" : "1.4");
        }
        const sub = node.querySelector(`[data-room-sub="${roomCssEscape(m.id)}"]`);
        if (sub) {
          sub.textContent = isExp
            ? ""
            : m.online
              ? roomT(`${m.projects.length} 个项目`, `${m.projects.length} project${m.projects.length === 1 ? "" : "s"}`)
              : roomT("离线", "Offline");
        }
      }

      if (isExp) {
        const offsets = satelliteOffsets(m.projects);
        m.projects.forEach((p, idx) => {
          const off = offsets[idx];
          const sx = a.x + off.dx * a.bloom;
          const sy = a.y + off.dy * a.bloom;
          const sat = pane.querySelector(`[data-room-proj="${roomCssEscape(p.id)}"]`);
          if (sat) {
            sat.setAttribute(
              "transform",
              `translate(${sx.toFixed(1)}, ${sy.toFixed(1)}) scale(${(0.72 + 0.28 * a.bloom).toFixed(3)})`,
            );
            sat.setAttribute("opacity", a.bloom.toFixed(3));
          }
          const edge = pane.querySelector(`[data-room-sat-edge="${roomCssEscape(p.id)}"]`);
          if (edge) {
            const mx = (a.x + sx) / 2;
            const my = (a.y + sy) / 2 - (off.dy === 0 ? 14 : 6);
            edge.setAttribute(
              "d",
              `M ${a.x.toFixed(1)} ${a.y.toFixed(1)} Q ${mx.toFixed(1)} ${my.toFixed(1)} ${sx.toFixed(1)} ${sy.toFixed(1)}`,
            );
            edge.setAttribute("stroke-opacity", a.bloom.toFixed(3));
          }
        });
      }
    }
  }

  function tick(now) {
    rafId = null;
    if (!visible || !currentView?.hasTeam || document.hidden) return;
    applyGraphFrame(now);
    if (!reducedMotion.matches) {
      rafId = requestAnimationFrame(tick);
    }
  }

  function renderOverlay(view) {
    const overlay = pane.querySelector("#room-stage-overlay");
    if (!overlay) return;
    const { foldedOffline } = visibleCanvasMembers(view.members, ui.expandedMemberId);
    const expM = ui.expandedMemberId
      ? view.members.find((m) => m.id === ui.expandedMemberId)
      : null;
    const selP =
      expM && ui.selectedProjectId
        ? expM.projects.find((p) => p.id === ui.selectedProjectId)
        : null;
    const showSearchBtn = !expM && view.members.length > 8;
    const locals = getLocalProjects();

    let dockHtml = "";
    if (selP) {
      const status = formatProjectStatusSummary(selP);
      dockHtml = `<div class="room-dock room-dock-project" data-room-stop="1">
        <div class="room-dock-head">
          <div class="room-dock-title">
            <strong>${esc(selP.displayName || selP.name)}</strong>
            <span class="room-status-pill ${status.tone}"><span class="room-session-dot ${status.tone}"></span><span>${esc(status.text)}</span></span>
          </div>
          <div class="room-dock-meta">
            <span class="mono room-dock-device">${esc(selP.device)}</span>
            ${expM.isMe && selP.localPath ? `<button type="button" class="secondary draft-btn" data-room-open-project="${esc(selP.localPath)}">${roomT("设置", "Settings")}</button>` : ""}
          </div>
        </div>
        <div class="room-dock-body">
          <p class="room-dock-doing${ui.descExpanded ? " expanded" : ""}">${esc(selP.doing)}</p>
          <button type="button" class="room-link-btn room-desc-toggle" data-room-action="toggle-desc" aria-expanded="${ui.descExpanded}"${ui.descExpanded ? "" : " hidden"}>${ui.descExpanded ? roomT("收起", "Collapse") : roomT("展开", "Expand")}</button>
        </div>
      </div>`;
    } else if (expM && !expM.projects.length) {
      dockHtml = `<div class="room-dock" data-room-stop="1">
        <div class="room-dock-copy">
          <div class="room-dock-title"><strong>${esc(expM.displayName)}</strong><span class="mono room-dock-device">${esc(expM.deviceInfo)}</span></div>
          <p class="room-dock-doing">${expM.isMe ? roomT("还没有注册本机项目，注册后队友即可向你的项目发消息。", "No local projects registered yet. Register one so teammates can message it.") : roomT("该成员暂未注册可公开联络的项目。", "This member has not registered any reachable projects yet.")}</p>
        </div>
        ${expM.isMe ? `<div class="room-dock-actions"><button type="button" class="primary draft-btn" data-room-action="register-project">${roomT("注册项目", "Register Project")}</button></div>` : ""}
      </div>`;
    } else if (!expM && view.members.length === 1) {
      dockHtml = `<div class="room-dock" data-room-stop="1">
        <div class="room-dock-copy">
          <div class="room-dock-title"><strong>${roomT("房间已就绪", "Room Ready")}</strong></div>
          <p class="room-dock-doing">${roomT(
            `把房间链接发给队友即可开始互联${!locals.length ? "；也可以先注册本机项目。" : "。"}`,
            `Share the room link with teammates to connect${!locals.length ? ", or register a local project first." : "."}`,
          )}</p>
        </div>
        <div class="room-dock-actions">
          ${!locals.length ? `<button type="button" class="secondary draft-btn" data-room-action="register-project">${roomT("注册项目", "Register Project")}</button>` : ""}
          <button type="button" class="primary draft-btn" data-room-action="quick-copy-link">${roomT("复制邀请链接", "Copy Invite Link")}</button>
        </div>
      </div>`;
    } else if (!expM && !locals.length && !ui.dismissedRegisterNudge) {
      dockHtml = `<div class="room-nudge" data-room-stop="1">
        <span>${roomT("还没有注册本机项目", "No local projects registered yet")}</span>
        <button type="button" class="room-link-btn" data-room-action="register-project">${roomT("去注册", "Register")}</button>
        <button type="button" class="room-nudge-close" data-room-action="dismiss-nudge" aria-label="${roomT("忽略提示", "Dismiss")}">×</button>
      </div>`;
    }

    overlay.innerHTML = `
      <header class="room-topbar">
        <div class="room-topbar-left">
          ${
            expM
              ? `<button type="button" class="room-crumb-back" data-room-action="exit-focus">
                  <svg class="icon" viewBox="0 0 24 24" aria-hidden="true"><path d="m15 6-6 6 6 6"/></svg>
                  <span>${esc(view.teamName)}</span>
                </button>
                <span class="room-crumb-sep">/</span>
                <span class="room-crumb-current">${esc(expM.displayName)}</span>`
              : `<h1 class="room-title">${esc(view.teamName)}</h1>
                <span class="notification-status ready room-online-badge">${roomT(`${view.onlineCount}/${view.totalCount} 在线`, `${view.onlineCount}/${view.totalCount} online`)}</span>`
          }
        </div>
        <div class="room-topbar-right" data-room-stop="1">
          ${
            showSearchBtn
              ? ui.searchOpen
                ? `<input id="room-search-input" class="room-search-input" type="search" value="${esc(ui.searchQuery)}" placeholder="${roomT("找成员或项目", "Find members or projects")}" aria-label="${roomT("查找成员或项目", "Find members or projects")}" autocomplete="off" spellcheck="false" />`
                : `<button type="button" class="secondary room-icon-btn" data-room-action="open-search" aria-label="${roomT("查找成员或项目", "Find members or projects")}">
                    <svg class="icon" viewBox="0 0 24 24" aria-hidden="true"><path d="m21 21-4.35-4.35M19 11a8 8 0 1 1-16 0 8 8 0 0 1 16 0"/></svg>
                  </button>`
              : ""
          }
          <button type="button" class="secondary draft-btn" data-room-action="toggle-invite" aria-expanded="${ui.inviteOpen}">
            <svg class="icon" viewBox="0 0 24 24" aria-hidden="true"><path d="M16 21v-2a4 4 0 0 0-4-4H6a4 4 0 0 0-4 4v2"/><circle cx="9" cy="7" r="4"/><path d="M19 8v6M22 11h-6"/></svg>
            <span>${roomT("邀请", "Invite")}</span>
          </button>
          <button type="button" class="secondary room-icon-btn" data-room-action="toggle-more" aria-label="${roomT("更多房间操作", "More room actions")}" aria-expanded="${ui.moreOpen}">
            <svg class="icon" viewBox="0 0 24 24" aria-hidden="true"><path d="M5 11.5v1m7-1v1m7-1v1"/></svg>
          </button>
          ${
            ui.inviteOpen
              ? `<div class="room-popover room-invite-popover" role="dialog" aria-label="${roomT("邀请加入房间", "Invite to room")}">
                  <div class="room-popover-head">
                    <strong>${roomT(`邀请加入 ${esc(view.teamName)}`, `Invite to ${esc(view.teamName)}`)}</strong>
                    <span class="small muted">${roomT("团队链接", "Team link")}</span>
                  </div>
                  ${
                    ui.inviteError
                      ? `<p class="room-inline-error">${esc(ui.inviteError)}</p>`
                      : `<div class="room-invite-row">
                          <div class="room-invite-url mono" title="${esc(ui.inviteUrl)}">${esc(ui.inviteLoading ? roomT("正在生成链接…", "Generating link…") : ui.inviteUrl || roomT("暂无可用链接", "No link available"))}</div>
                          <button type="button" class="primary draft-btn" data-room-action="copy-invite-url" ${ui.inviteLoading || !ui.inviteUrl ? "disabled" : ""}>${roomT("复制", "Copy")}</button>
                        </div>`
                  }
                  ${
                    ui.personalCode
                      ? `<div class="room-personal-box">
                          <div class="small muted">${roomT("个人设备一次性码（24 小时有效）：", "One-time personal device code (valid 24 hours):")}</div>
                          <div class="room-invite-row">
                            <div class="room-invite-url mono" title="${esc(ui.personalCode)}">${esc(ui.personalCode)}</div>
                            <button type="button" class="secondary draft-btn" data-room-action="copy-personal-code">${roomT("复制", "Copy")}</button>
                          </div>
                        </div>`
                      : ""
                  }
                  <div class="room-popover-foot">
                    <button type="button" class="room-link-btn" data-room-action="personal-invite">${roomT("添加我的另一台电脑", "Add another Mac of mine")}</button>
                    <button type="button" class="room-muted-btn" data-room-action="rotate-link">${roomT("更换链接", "Rotate link")}</button>
                  </div>
                </div>`
              : ""
          }
          ${
            ui.moreOpen
              ? `<div class="room-popover room-more-popover" role="menu">
                  <button type="button" class="menu-item" data-room-action="edit-nickname">${roomT("修改我的昵称…", "Edit my nickname…")}</button>
                  <div class="room-menu-sep"></div>
                  <button type="button" class="menu-item danger" data-room-action="leave-room">${roomT("离开房间…", "Leave room…")}</button>
                </div>`
              : ""
          }
        </div>
      </header>
      ${
        !expM && foldedOffline.length
          ? `<div class="room-offline-wrap" data-room-stop="1">
              <button type="button" class="room-offline-pill" data-room-action="toggle-offline" aria-expanded="${ui.offlineMenuOpen}"><span>${roomT(`离线 ${foldedOffline.length} 人`, `${foldedOffline.length} offline`)}</span><svg class="icon room-offline-chevron" viewBox="0 0 24 24" aria-hidden="true"><path d="m6 9 6 6 6-6"/></svg></button>
              ${
                ui.offlineMenuOpen
                  ? `<div class="room-popover room-offline-popover" role="menu">
                      <div class="room-offline-head">${roomT("离线成员（点击可看项目）", "Offline members (click to view projects)")}</div>
                      ${foldedOffline
                        .map(
                          (om) => `<button type="button" class="room-offline-item" data-room-focus-member="${esc(om.id)}">
                            <span>${esc(om.displayName)}</span>
                            <span class="small muted">${roomT(`${om.projects.length} 个项目`, `${om.projects.length} project${om.projects.length === 1 ? "" : "s"}`)}</span>
                          </button>`,
                        )
                        .join("")}
                    </div>`
                  : ""
              }
            </div>`
          : ""
      }
      ${dockHtml}
    `;

    syncDockDescToggle();

    const searchInput = overlay.querySelector("#room-search-input");
    if (searchInput) {
      searchInput.addEventListener("input", (event) => {
        ui.searchQuery = event.target.value;
        applyGraphFrame(performance.now());
      });
      searchInput.addEventListener("keydown", (event) => {
        if (event.key === "Escape") {
          ui.searchQuery = "";
          ui.searchOpen = false;
          renderOverlay(currentView);
          applyGraphFrame(performance.now());
        }
      });
    }
  }

  function renderOnboarding(view) {
    stopRaf();
    svgMounted = false;
    lastGraphSignature = "";
    pane.className = "content room-content room-onboarding-pane";

    if (reconnecting) {
      pane.innerHTML = `<div class="room-onboarding">
        <header class="project-header"><h1>${roomT("正在连接房间…", "Connecting to Room…")}</h1></header>
        <p class="muted">${roomT("正在重新载入房间与成员列表，请稍候。", "Reloading room and member list…")}</p>
      </div>`;
      return;
    }

    const isJoin = ui.roomTab === "join";
    const personPreview = ui.customAccount.trim() || ui.personInput.trim() || view.person || "";
    const shownNick = ui.personInput.trim();
    const hintText = ui.customAccount.trim()
      ? roomT(
          `自定义账号 ${ui.customAccount.trim()}${shownNick ? ` · 昵称 ${shownNick}` : ""}`,
          `Custom account ${ui.customAccount.trim()}${shownNick ? ` · Nickname ${shownNick}` : ""}`,
        )
      : shownNick
        ? roomT(
            `队友将看到 ${shownNick}（中文会自动生成拼音账号）`,
            `Teammates will see ${shownNick} (non-ASCII names automatically generate a slug account)`,
          )
        : roomT("请输入队友在房间里看到的称呼", "Enter the name teammates will see in the room");

    pane.innerHTML = `<div class="room-onboarding">
      <header class="room-onboarding-header">
        <h1>${roomT("加入或创建房间", "Join or Create a Room")}</h1>
        <p class="muted">${roomT("加入同一个房间后，成员的 Claude Code / Codex / AGY 可以互相发现与对话。", "Once in the same room, teammates' Claude Code / Codex / AGY sessions can discover and message each other.")}</p>
      </header>
      <div class="room-tabs" role="tablist" aria-label="${roomT("加入或创建房间", "Join or create a room")}">
        <button type="button" role="tab" aria-selected="${isJoin}" class="room-tab${isJoin ? " active" : ""}" data-room-tab="join">${roomT("加入房间", "Join Room")}</button>
        <button type="button" role="tab" aria-selected="${!isJoin}" class="room-tab${!isJoin ? " active" : ""}" data-room-tab="create">${roomT("创建房间", "Create Room")}</button>
      </div>
      <form id="room-onboarding-form" class="room-form" autocomplete="off">
        ${
          isJoin
            ? `<div class="room-field">
                <div class="room-field-head">
                  <label for="room-ticket">${ui.joinSubMode === "teammate" ? roomT("房间邀请链接或邀请码", "Room invite link or code") : roomT("来自你另一台电脑的个人邀请码", "Personal invite code from your other computer")}</label>
                  <button type="button" class="room-link-btn" data-room-action="toggle-join-submode">${ui.joinSubMode === "teammate" ? roomT("这是我的另一台电脑？", "Is this another Mac of mine?") : roomT("← 改用房间邀请链接", "← Use room invite link")}</button>
                </div>
                <input id="room-ticket" name="ticket" value="${esc(ui.ticketInput)}" placeholder="${ui.joinSubMode === "teammate" ? roomT("粘贴队友发来的邀请链接或整段邀请语", "Paste the invite link or full invite message from a teammate") : roomT("粘贴另一台电脑生成的个人邀请码", "Paste the personal invite code from your other computer")}" required spellcheck="false" />
                <p class="small muted">${ui.joinSubMode === "teammate" ? roomT("支持直接粘贴整段邀请语，会自动提取链接。", "You can paste the full invite message—the link is extracted automatically.") : roomT("在另一台已入房电脑的 Starling 房间右上角「邀请 → 添加我的另一台电脑」获取。", 'Get this on your other computer in Starling under Room → Invite → "Add another Mac of mine".')}</p>
              </div>`
            : `<div class="room-field">
                <label for="room-team-name">${roomT("房间名称", "Room Name")}</label>
                <input id="room-team-name" name="team_name" value="${esc(ui.teamNameInput)}" placeholder="${roomT("比如 研发一组、core-dev", "e.g. core-dev, design-team")}" required spellcheck="false" />
              </div>`
        }
        <div class="room-field">
          <label for="room-person">${roomT("你的称呼", "Your Name")}</label>
          <input id="room-person" name="person" value="${esc(ui.personInput)}" placeholder="${roomT("比如 陈汉斌 或 alice", "e.g. Alice or Alex Chen")}" required spellcheck="false" />
          <div class="room-field-foot">
            <span class="small muted">${esc(hintText)}</span>
            <button type="button" class="room-link-btn" data-room-action="toggle-account-edit">${ui.showAccountEdit ? roomT("收起", "Hide") : roomT("自定义账号名", "Custom account ID")}</button>
          </div>
        </div>
        ${
          ui.showAccountEdit
            ? `<div class="room-field">
                <label for="room-custom-account">${roomT("自定义账号名（英文、数字和连字符）", "Custom account ID (letters, digits, and hyphens)")}</label>
                <input id="room-custom-account" class="mono" name="custom_account" value="${esc(ui.customAccount)}" placeholder="${esc(personPreview)}" spellcheck="false" />
              </div>`
            : ""
        }
        ${
          !isJoin
            ? `<details class="room-advanced"${ui.relayInput ? " open" : ""}>
                <summary>${roomT("高级设置：自定义中继服务器（可选）", "Advanced: Custom relay server (optional)")}</summary>
                <div class="room-field">
                  <input name="relay" class="mono" value="${esc(ui.relayInput)}" placeholder="${roomT("留空默认使用 https://relay.maxgent.cc", "Leave blank to use https://relay.maxgent.cc")}" spellcheck="false" />
                </div>
              </details>`
            : ""
        }
        ${
          ui.formError
            ? `<div class="room-error-box" role="alert">
                <p>${esc(ui.formError)}</p>
                ${
                  ui.formOwnerHint
                    ? `<button type="button" class="secondary draft-btn" data-room-action="retry-as-owner" data-room-owner="${esc(ui.formOwnerHint)}">${roomT(`以 ${esc(ui.formOwnerHint)} 身份加入`, `Join as ${esc(ui.formOwnerHint)}`)}</button>`
                    : ""
                }
              </div>`
            : ""
        }
        <div class="room-submit-row">
          <button type="submit" class="primary" ${ui.submitting ? "disabled" : ""}>${ui.submitting ? (isJoin ? roomT("正在加入…", "Joining…") : roomT("正在创建…", "Creating…")) : isJoin ? roomT("加入房间", "Join Room") : roomT("创建房间", "Create Room")}</button>
          <span class="small muted">${isJoin ? roomT("需要至少有一台房间成员设备在线", "Requires at least one room member device to be online") : roomT("创建后可在右上角一键复制短链接", "After creating, copy the invite link from the top-right Invite button")}</span>
        </div>
      </form>
    </div>`;
  }

  function graphSignature(view) {
    return JSON.stringify({
      team: view.teamName,
      exp: ui.expandedMemberId,
      members: view.members.map((m) => ({
        id: m.id,
        nick: m.nick,
        online: m.online,
        busy: m.busy,
        dev: m.deviceInfo,
        projs: m.projects.map((p) => [p.id, p.displayName, p.isCloud, p.status, p.sessions.length]),
      })),
    });
  }

  function renderPane(view, reason) {
    if (!pane) return;
    if (!view.hasTeam) {
      renderOnboarding(view);
      return;
    }

    if (reconnecting) {
      stopRaf();
      svgMounted = false;
      pane.className = "content room-content room-onboarding-pane";
      pane.innerHTML = `<div class="room-onboarding">
        <header class="project-header"><h1>${roomT("正在切换房间…", "Switching Room…")}</h1></header>
        <p class="muted">${roomT("正在重新连接 Starling 引擎，请稍候。", "Reconnecting to the Starling engine…")}</p>
      </div>`;
      return;
    }

    // Validate expandedMemberId / selectedProjectId still exist after refresh.
    if (ui.expandedMemberId) {
      const member = view.members.find((m) => m.id === ui.expandedMemberId);
      if (!member) {
        ui.expandedMemberId = null;
        ui.selectedProjectId = null;
      } else if (
        ui.selectedProjectId &&
        !member.projects.some((p) => p.id === ui.selectedProjectId)
      ) {
        ui.selectedProjectId = member.projects[0]?.id || null;
      }
    }

    pane.className = "content room-content room-constellation-pane";
    if (!svgMounted || !pane.querySelector("#room-constellation-svg")) {
      pane.innerHTML = `
        <svg id="room-constellation-svg" class="room-svg" viewBox="0 0 ${ROOM_VIEW_W} ${ROOM_VIEW_H}" aria-label="${roomT("房间成员关系图谱", "Room member constellation")}">
          <g id="room-layer-edges"></g>
          <g id="room-layer-beads" class="room-no-pointer"></g>
          <g id="room-layer-sat-edges" class="room-no-pointer"></g>
          <g id="room-layer-nodes"></g>
          <g id="room-layer-sats"></g>
        </svg>
        <div id="room-stage-overlay" class="room-stage-overlay"></div>`;
      svgMounted = true;
      lastGraphSignature = "";
    }

    const sig = graphSignature(view);
    if (sig !== lastGraphSignature || reason === "enter") {
      lastGraphSignature = sig;
      buildStableSvgDom(view);
    }
    renderOverlay(view);
    applyGraphFrame(performance.now());
    startRaf();
  }

  function focusMember(id) {
    if (!currentView?.hasTeam) return;
    const member = currentView.members.find((m) => m.id === id);
    if (!member) return;
    ui.expandedMemberId = id;
    ui.selectedProjectId = member.projects[0]?.id || null;
    ui.descExpanded = false;
    ui.inviteOpen = false;
    ui.moreOpen = false;
    ui.offlineMenuOpen = false;
    buildStableSvgDom(currentView);
    renderOverlay(currentView);
    applyGraphFrame(performance.now());
    startRaf();
  }

  function exitFocus() {
    if (!currentView?.hasTeam) return;
    const { foldedOffline } = visibleCanvasMembers(currentView.members, ui.expandedMemberId);
    const wasOfflineFolded =
      ui.expandedMemberId && foldedOffline.some((m) => m.id === ui.expandedMemberId);
    ui.expandedMemberId = null;
    ui.selectedProjectId = null;
    ui.descExpanded = false;
    ui.inviteOpen = false;
    ui.moreOpen = false;
    ui.offlineMenuOpen = false;
    if (wasOfflineFolded) buildStableSvgDom(currentView);
    else rebuildSatellites(currentView);
    renderOverlay(currentView);
    applyGraphFrame(performance.now());
  }

  async function copyText(text, successLabel) {
    try {
      await navigator.clipboard.writeText(text);
      toast(successLabel);
      return true;
    } catch {
      toast(roomT("无法访问剪贴板，请手动复制。", "Could not access clipboard. Please copy manually."), true);
      return false;
    }
  }

  async function ensureInviteLink(rotate = false) {
    ui.inviteLoading = true;
    ui.inviteError = "";
    if (visible && currentView?.hasTeam) renderOverlay(currentView);
    try {
      const info = await client.getLink(rotate);
      ui.inviteUrl = info.url || "";
      if (rotate && ui.inviteUrl) {
        await copyText(ui.inviteUrl, roomT("已更换并复制新的房间邀请链接", "Rotated and copied new invite link"));
      }
    } catch (failure) {
      ui.inviteError = parseRoomError(failure).text;
    } finally {
      ui.inviteLoading = false;
      if (visible && currentView?.hasTeam) renderOverlay(currentView);
    }
  }

  async function triggerReconnect(notice) {
    reconnecting = true;
    if (notice) toast(notice);
    if (visible && currentView) renderPane(currentView, "reconnect");
    clearTimeout(reconnectTimer);

    if (nativeBridge) {
      try {
        await nativeBridge.postMessage({ op: "reconnect", pane: "room" });
        reconnectTimer = setTimeout(() => {
          reconnecting = false;
          const brand = globalThis.peerlyI18n?.brand?.() || "Starling";
          toast(roomT(
            `房间已切换，如果界面未刷新请关闭并重新打开 ${brand} 窗口。`,
            `Room switched. If the window does not refresh, close and reopen ${brand}.`,
          ), true);
          void client.refresh();
        }, 12000);
        return;
      } catch {
        // Fall through to local refresh.
      }
    }
    setTimeout(() => {
      reconnecting = false;
      void client.refresh();
    }, 600);
  }

  function openNicknameModal() {
    ui.moreOpen = false;
    if (currentView?.hasTeam) renderOverlay(currentView);
    openModal(
      roomT("修改我的昵称", "Edit My Nickname"),
      `<div class="room-field">
        <label for="room-nickname-input">${roomT(
          `队友看到的昵称（留空则仅显示账号 ${esc(currentView?.person || "")}）`,
          `Display name seen by teammates (leave blank to show account ${esc(currentView?.person || "")})`,
        )}</label>
        <input id="room-nickname-input" name="nickname" value="${esc(currentView?.nickname || "")}" maxlength="20" placeholder="${roomT("比如 陈汉斌", "e.g. Alex Chen")}" autocomplete="off" spellcheck="false" />
      </div>`,
      `<button class="primary" type="submit">${roomT("保存", "Save")}</button>`,
      async (form) => {
        const nextName = form.elements.nickname.value;
        await client.updateNickname(nextName);
        toast(nextName.trim() ? roomT("已更新昵称", "Nickname updated") : roomT("已清除昵称", "Nickname cleared"));
        return true;
      },
    );
  }

  function openLeaveConfirm() {
    ui.moreOpen = false;
    if (currentView?.hasTeam) renderOverlay(currentView);
    confirm(
      roomT(`离开房间 ${currentView?.teamName || ""}？`, `Leave room ${currentView?.teamName || ""}?`),
      roomT(
        "离开后将断开与房间内成员的连接。本机已注册的项目和 Grok 云端配置都会保留。",
        "You will disconnect from room members. Local registered projects and Grok cloud settings will be kept.",
      ),
      roomT("离开房间", "Leave Room"),
      async () => {
        try {
          await client.leaveTeam(false);
          closeModal();
          await triggerReconnect(roomT("已离开房间", "Left room"));
          return false;
        } catch (failure) {
          const parsed = parseRoomError(failure);
          if (parsed.kind === "leave_offline") {
            closeModal();
            confirm(
              roomT("强制离开房间？", "Force leave room?"),
              roomT(
                "当前没有其他成员在线接收通知。强制离开后，其他成员电脑仍会短暂看到这台设备，之后需要手动移除。",
                "No other member is online to receive the leave notice. After force leaving, other computers may briefly still show this device.",
              ),
              roomT("强制离开", "Force Leave"),
              async () => {
                await client.leaveTeam(true);
                closeModal();
                await triggerReconnect(roomT("已离开房间", "Left room"));
                return false;
              },
              true,
            );
            return false;
          }
          throw Error(parsed.text);
        }
      },
      true,
    );
  }

  async function submitOnboarding(overridePerson = null) {
    if (ui.submitting) return;
    const isJoin = ui.roomTab === "join";
    const typedPerson = overridePerson ?? ui.personInput.trim();
    const account = overridePerson ? overridePerson : ui.customAccount.trim() || typedPerson;
    const written = overridePerson ? undefined : ui.customAccount.trim() ? typedPerson : undefined;

    if (!account) {
      ui.formError = roomT("请先填写你的称呼。", "Enter your display name first.");
      renderOnboarding(currentView || client.view());
      return;
    }
    if (isJoin && !extractInviteToken(ui.ticketInput)) {
      ui.formError = roomT("请粘贴房间邀请链接或邀请码。", "Paste a room invite link or code.");
      renderOnboarding(currentView || client.view());
      return;
    }
    if (!isJoin && !ui.teamNameInput.trim()) {
      ui.formError = roomT("请填写房间名称。", "Enter a room name.");
      renderOnboarding(currentView || client.view());
      return;
    }

    ui.submitting = true;
    ui.formError = "";
    ui.formOwnerHint = null;
    renderOnboarding(currentView || client.view());
    try {
      if (isJoin) {
        const res = await client.joinTeam({
          ticket: ui.ticketInput,
          person: account,
          written,
        });
        ui.submitting = false;
        await triggerReconnect(roomT(`已加入房间 ${res.team_name || res.name || ""}`, `Joined room ${res.team_name || res.name || ""}`));
      } else {
        const res = await client.createTeam({
          name: ui.teamNameInput,
          person: account,
          written,
          relay: ui.relayInput,
        });
        ui.submitting = false;
        await triggerReconnect(roomT(`已创建房间 ${res.team_name || res.name || ""}`, `Created room ${res.team_name || res.name || ""}`));
      }
    } catch (failure) {
      ui.submitting = false;
      const parsed = parseRoomError(failure);
      ui.formError = parsed.text;
      ui.formOwnerHint = parsed.owner || null;
      renderOnboarding(currentView || client.view());
    }
  }

  navButton?.addEventListener("click", () => {
    enter();
  });

  pane?.addEventListener("click", (event) => {
    const tabBtn = event.target.closest("[data-room-tab]");
    if (tabBtn) {
      ui.roomTab = tabBtn.dataset.roomTab;
      ui.formError = "";
      ui.formOwnerHint = null;
      renderOnboarding(currentView || client.view());
      return;
    }

    const openProjBtn = event.target.closest("[data-room-open-project]");
    if (openProjBtn) {
      onOpenProject?.(openProjBtn.dataset.roomOpenProject);
      return;
    }

    const focusOfflineBtn = event.target.closest("[data-room-focus-member]");
    if (focusOfflineBtn) {
      focusMember(focusOfflineBtn.dataset.roomFocusMember);
      return;
    }

    const actionEl = event.target.closest("[data-room-action]");
    if (actionEl) {
      const action = actionEl.dataset.roomAction;
      if (action === "exit-focus") exitFocus();
      else if (action === "toggle-desc") {
        ui.descExpanded = !ui.descExpanded;
        renderOverlay(currentView);
      } else if (action === "open-search") {
        ui.searchOpen = true;
        ui.inviteOpen = false;
        ui.moreOpen = false;
        renderOverlay(currentView);
        pane.querySelector("#room-search-input")?.focus();
      } else if (action === "toggle-invite") {
        ui.inviteOpen = !ui.inviteOpen;
        ui.moreOpen = false;
        ui.offlineMenuOpen = false;
        ui.personalCode = "";
        renderOverlay(currentView);
        if (ui.inviteOpen) void ensureInviteLink(false);
      } else if (action === "copy-invite-url") {
        if (ui.inviteUrl) {
          void copyText(ui.inviteUrl, roomT("已复制房间邀请链接", "Room invite link copied")).then(() => {
            ui.inviteOpen = false;
            if (visible && currentView?.hasTeam) renderOverlay(currentView);
          });
        }
      } else if (action === "quick-copy-link") {
        void client.getLink(false).then(
          (info) => copyText(info.url, roomT("已复制房间邀请链接", "Room invite link copied")),
          (err) => toast(parseRoomError(err).text, true),
        );
      } else if (action === "personal-invite") {
        void client.createPersonalInvite(24).then(
          (info) => {
            ui.personalCode = info.code || info.ticket || "";
            if (visible && currentView?.hasTeam) renderOverlay(currentView);
            if (ui.personalCode) {
              void copyText(
                ui.personalCode,
                roomT("已复制个人设备一次性码（24 小时有效）", "Personal invite code copied (valid 24 hours)"),
              );
            }
          },
          (err) => toast(parseRoomError(err).text, true),
        );
      } else if (action === "copy-personal-code") {
        if (ui.personalCode) {
          void copyText(ui.personalCode, roomT("已复制个人设备一次性码", "Personal invite code copied"));
        }
      } else if (action === "rotate-link") {
        ui.inviteOpen = false;
        renderOverlay(currentView);
        confirm(
          roomT("更换房间邀请链接？", "Rotate room invite link?"),
          roomT(
            "旧的房间链接将立即失效，已加入的成员不受影响。",
            "The previous room link will stop working immediately. Existing members are unaffected.",
          ),
          roomT("更换链接", "Rotate Link"),
          async () => {
            await ensureInviteLink(true);
            return true;
          },
        );
      } else if (action === "toggle-more") {
        ui.moreOpen = !ui.moreOpen;
        ui.inviteOpen = false;
        ui.offlineMenuOpen = false;
        renderOverlay(currentView);
      } else if (action === "toggle-offline") {
        ui.offlineMenuOpen = !ui.offlineMenuOpen;
        ui.inviteOpen = false;
        ui.moreOpen = false;
        renderOverlay(currentView);
      } else if (action === "edit-nickname") {
        openNicknameModal();
      } else if (action === "leave-room") {
        openLeaveConfirm();
      } else if (action === "register-project") {
        onRegisterProject?.();
      } else if (action === "dismiss-nudge") {
        ui.dismissedRegisterNudge = true;
        renderOverlay(currentView);
      } else if (action === "toggle-join-submode") {
        ui.joinSubMode = ui.joinSubMode === "teammate" ? "mine" : "teammate";
        ui.formError = "";
        ui.formOwnerHint = null;
        renderOnboarding(currentView || client.view());
      } else if (action === "toggle-account-edit") {
        ui.showAccountEdit = !ui.showAccountEdit;
        renderOnboarding(currentView || client.view());
      } else if (action === "retry-as-owner") {
        const owner = actionEl.dataset.roomOwner;
        if (owner) void submitOnboarding(owner);
      }
      return;
    }

    if (event.target.closest("[data-room-stop]")) return;

    // SVG constellation click delegation (safe across animation frames).
    const projNode = event.target.closest("[data-room-proj]");
    if (projNode) {
      ui.selectedProjectId = projNode.dataset.roomProj;
      ui.descExpanded = false;
      rebuildSatellites(currentView);
      renderOverlay(currentView);
      applyGraphFrame(performance.now());
      return;
    }

    const memberNode = event.target.closest("[data-room-member]");
    if (memberNode) {
      const id = memberNode.dataset.roomMember;
      if (ui.expandedMemberId === id) exitFocus();
      else focusMember(id);
      return;
    }

    if (ui.inviteOpen || ui.moreOpen || ui.offlineMenuOpen) {
      ui.inviteOpen = false;
      ui.moreOpen = false;
      ui.offlineMenuOpen = false;
      renderOverlay(currentView);
      return;
    }

    if (ui.expandedMemberId) {
      exitFocus();
    }
  });

  pane?.addEventListener("input", (event) => {
    if (!event.target.closest("#room-onboarding-form")) return;
    const { name, value } = event.target;
    if (name === "ticket") ui.ticketInput = value;
    else if (name === "team_name") ui.teamNameInput = value;
    else if (name === "person") {
      ui.personInput = value;
      ui.personTouched = true;
    } else if (name === "custom_account") ui.customAccount = value;
    else if (name === "relay") ui.relayInput = value;
  });

  pane?.addEventListener("submit", (event) => {
    if (event.target.id !== "room-onboarding-form") return;
    event.preventDefault();
    void submitOnboarding();
  });

  document.addEventListener("keydown", (event) => {
    if (!visible || !currentView?.hasTeam) return;
    if (event.key === "Escape") {
      if (ui.inviteOpen || ui.moreOpen || ui.offlineMenuOpen) {
        ui.inviteOpen = false;
        ui.moreOpen = false;
        ui.offlineMenuOpen = false;
        renderOverlay(currentView);
      } else if (ui.expandedMemberId) {
        exitFocus();
      }
    }
  });

  function syncDockDescToggle() {
    if (!visible || !pane) return;
    syncClampedToggle(
      pane.querySelector(".room-dock-doing"),
      pane.querySelector(".room-desc-toggle"),
      ui.descExpanded,
    );
  }

  document.addEventListener("visibilitychange", () => {
    if (document.hidden) stopRaf();
    else if (visible && currentView?.hasTeam) startRaf();
  });

  if (typeof window !== "undefined") {
    window.addEventListener("resize", syncDockDescToggle);
  }

  function enter() {
    onEnter?.();
    visible = true;
    pane.hidden = false;
    renderSidebar(currentView || client.view());
    renderPane(currentView || client.view(), "enter");
    void client.refresh();
    clearInterval(pollTimer);
    pollTimer = setInterval(() => {
      if (!document.hidden && visible) void client.refresh();
    }, 5000);
  }

  function leave() {
    if (!visible) return;
    visible = false;
    pane.hidden = true;
    stopRaf();
    clearInterval(pollTimer);
    pollTimer = null;
    ui.inviteOpen = false;
    ui.moreOpen = false;
    ui.offlineMenuOpen = false;
    if (currentView) renderSidebar(currentView);
    onLeave?.();
  }

  globalThis.peerlyI18n?.onChange?.(() => {
    lastGraphSignature = "";
    const v = client.view();
    currentView = v;
    renderSidebar(v);
    if (visible) renderPane(v, "lang");
  });

  return {
    enter,
    leave,
    refresh: () => client.refresh(),
    sync: () => client.sync(),
    active: () => visible,
    hasTeam: () => Boolean(currentView?.hasTeam),
    view: () => currentView || client.view(),
  };
}
