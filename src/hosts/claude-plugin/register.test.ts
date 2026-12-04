// `claude plugin test <plugin folder>` with this file beside register.ts: the mod against the engine's own `$`, the
// engine's CLI (`reason-network at`) answered by `process.run` hooks.
import { expect, mock, test } from "claude-code/testing"
import type { On, PromptAutocompleteInput, PromptAutocompleteResult } from "claude-code"
import type { Engine } from "claude-code/testing"

// What the engine's list shows: a row a person (their machine as a whole), as their address files have it.
const PICKS = [
  {
    handle: "chunlin",
    address: "chunlin@laptop",
    description: "春林（chunlin） · 整台电脑：由它选项目，开新会话接待 · 在线",
    person: "chunlin",
    project: "",
    person_name: "春林",
    device: "春林（chunlin）",
  },
  { handle: "alex-api", address: "alex@mbp/api", description: "alex/api · 离线，上线后送达", person: "alex", project: "api" },
]
const WAITING = [{ handle: "bob", hint: "bob：还没见过 TA 上线，等 TA 上线后才能看到 TA 的项目" }]

type Ran = { argv: readonly string[]; stdin?: string }

// The engine beneath the mod: its CLI answers `list` with `picks` (or `listed`), `send` with `sent`.
// The prompt box, which a dropped prompt stays in.
const box = { text: "" }

// `takes`: how long (ms) `send` runs before it answers, or, `stopped`, before it is stopped at its time (the engine's
// `$.process.run` then throws).
function engine(
  on: On,
  answers: { listed?: string; queried?: string; sent?: string; takes?: number; stopped?: boolean },
) {
  const ran: Ran[] = []
  const clock = mock.clock(on, { now: 1_000_000 })
  on("prompt.read", () => ({ value: { text: box.text, cursor: box.text.length } }))
  on("prompt.fill", (_, e) => {
    box.text = e.text
    return { isFilled: true }
  })
  on("session.id", () => ({ value: "sid-1" }))
  on("session.cwd", () => ({ value: "/work/app" }))
  on("ui.toast", () => ({ value: undefined }))
  on("prompt.autocomplete", () => ({ suggestions: [] }))
  on("prompt.submit", (_, e) => ({ text: e.text }))
  on("process.run", async (_, e) => {
    ran.push({ argv: e.argv, stdin: e.init?.stdin })
    if (e.argv[2] === "send" && answers.takes) await clock.advance(answers.takes)
    if (e.argv[2] === "send" && answers.stopped) throw new Error(`aborted: still running after ${answers.takes ?? 0}ms`)
    const listed = answers.listed ?? JSON.stringify({ ok: true, picks: PICKS, waiting: WAITING })
    const queried = e.argv.includes("--query") ? answers.queried : undefined
    const out = e.argv[2] === "list" ? (queried ?? listed) : (answers.sent ?? "")
    return { value: { exitCode: 0, stdout: out, stderr: "", isStdoutTruncated: false, isStderrTruncated: false } }
  })
  Object.assign(ran, { clock })
  return ran as Ran[] & { clock: typeof clock }
}

const typed = (text: string, start = 0) => ({ text, cursor: text.length, token: text.slice(start), start })
// The engine typing in the prompt box (raised as a session does; its call isn't in the kit's types).
type Completing = { autocomplete: (e: PromptAutocompleteInput) => Promise<PromptAutocompleteResult> }
const complete = ($: Engine, text: string, start = 0) => ($.prompt as unknown as Completing).autocomplete(typed(text, start))
const composer = (text: string) => ({ text, wait: false, origin: { kind: "composer" as const } })

test("nothing of ours is listed here: people are Claude Code's own rows (their files); sessions are typed out", async ($, on) => {
  const ran = engine(on, {})
  const labels = async (text: string) => (await complete($, text)).suggestions.map((s) => s.label)
  for (const text of ["@chun", "@chunlin", "@chunlin-w", "@api", "@chunlin-warehouse-", "@claude"]) {
    expect(await labels(text)).toEqual([])
  }
  expect(ran[0]?.argv.slice(1)).toEqual(["at", "list", "--from", "claude-code:sid-1"])
  // The list is asked for once while it is fresh.
  expect(ran.length).toBe(1)
  // Further in the prompt, an @ is the engine's (files): nothing of ours.
  expect((await complete($, "look at @bob", 8)).suggestions).toEqual([])
})

test("Chinese the engine reads: what it finds is Claude Code's to list, as files", async ($, on) => {
  const ran = engine(on, { queried: JSON.stringify({ ok: true, picks: [PICKS[0]] }) })
  const asking = complete($, "@春林")
  await ran.clock.advance(200)
  expect((await asking).suggestions).toEqual([])
  expect(ran[1]?.argv.slice(1)).toEqual(["at", "list", "--from", "claude-code:sid-1", "--query", "春林"])
})

test("Chinese naming a teammate with nothing to pick says why", async ($, on) => {
  const hint = "鲍勃（bob）：还没见过 TA 上线，等 TA 上线后才能看到 TA 的项目"
  const ran = engine(on, { queried: JSON.stringify({ ok: true, picks: [], hints: [hint] }) })
  const asked = complete($, "@鲍勃")
  await ran.clock.advance(200)
  expect((await asked).suggestions).toEqual([{ text: "@鲍勃", label: "Peerly", description: hint }])
})

test("when the engine can't read Chinese, nothing is said, and it isn't asked again at once", async ($, on) => {
  const ran = engine(on, { queried: "not json" })
  const read = async (text: string) => {
    const asking = complete($, text)
    await ran.clock.advance(200)
    return (await asking).suggestions
  }
  expect(await read("@仓库")).toEqual([])
  expect((await complete($, "@陈")).suggestions).toEqual([])
  expect(ran.filter((r) => r.argv.includes("--query")).length).toBe(1)
})

test("Chinese is read once typing rests: a key typed meanwhile asks for itself", async ($, on) => {
  const hint = "鲍勃（bob）：还没见过 TA 上线"
  const ran = engine(on, { queried: JSON.stringify({ ok: true, picks: [], hints: [hint] }) })
  await complete($, "@a")
  const first = complete($, "@鲍").catch(() => undefined)
  const second = complete($, "@鲍勃")
  await ran.clock.advance(200)
  await first
  expect((await second).suggestions.map((s) => s.description)).toEqual([hint])
  // The same query again, while what it said is fresh: not asked again.
  expect((await complete($, "@鲍勃")).suggestions.map((s) => s.description)).toEqual([hint])
  expect(ran.filter((r) => r.argv.includes("--query")).map((r) => r.argv.at(-1))).toEqual(["鲍勃"])
})

test("a name that finds nothing says why, in a row that sends nothing", async ($, on) => {
  engine(on, {})
  const r = await complete($, "@bob")
  expect(r.suggestions).toEqual([{ text: "@bob", label: "Peerly", description: WAITING[0]!.hint }])
  // What looks like a file's path, or names nobody: nothing.
  expect((await complete($, "@src/bob")).suggestions).toEqual([])
  expect((await complete($, "@zzz")).suggestions).toEqual([])
})

test("in a folder off the network, a teammate's name says how to put it on; another name says nothing", async ($, on) => {
  const hint = "这个目录不在网络上：先运行 `reason-network project add .`，才能 @ 队友"
  const off = { ok: false, error: "This folder isn't in a project registered", waiting: [{ handle: "chunlin", hint }] }
  const ran = engine(on, { listed: JSON.stringify(off), queried: JSON.stringify({ ...off, hints: [hint] }) })
  expect((await complete($, "@chunlin")).suggestions.map((s) => s.description)).toEqual([hint])
  const asking = complete($, "@春林")
  await ran.clock.advance(200)
  expect((await asking).suggestions.map((s) => s.description)).toEqual([hint])
  for (const text of ["@Makefile", "@main", "@README.md"]) expect((await complete($, text)).suggestions).toEqual([])
})

test("with no daemon nothing is listed, and it isn't asked again on every key", async ($, on) => {
  const ran = engine(on, { listed: JSON.stringify({ ok: false, error: "the network daemon isn't running" }) })
  expect((await complete($, "@c")).suggestions).toEqual([])
  expect((await complete($, "@ch")).suggestions).toEqual([])
  expect(ran.length).toBe(1)
})

test("an engine that doesn't answer isn't waited on at every key", async ($, on) => {
  const ran: string[] = []
  mock.clock(on, { now: 1_000_000 })
  on("session.id", () => ({ value: "sid-1" }))
  on("prompt.autocomplete", () => ({ suggestions: [] }))
  on("process.run", (_, e) => {
    ran.push(e.argv[2] ?? "")
    throw new Error("timed out")
  })
  expect((await complete($, "@c")).suggestions).toEqual([])
  expect((await complete($, "@ch")).suggestions).toEqual([])
  expect(ran.length).toBe(1)
})

test("a prompt the engine says is a send is sent and kept from the model", async ($, on) => {
  const receipt = { send: true, ok: true, id: "01M", text: "✅ 已发出：chunlin / warehouse / 等待分配。上方“已阻止 / blocked”只表示未交给 AI。" }
  const ran = engine(on, { sent: JSON.stringify(receipt) })
  const r = await $.prompt.submit(composer("@chunlin-warehouse-claude 接口已经更新，请检查兼容性"))
  expect(r.drop).toBe(receipt.text)
  const send = ran.find((x) => x.argv[2] === "send")!
  expect(send.argv.slice(1)).toEqual(["at", "send", "--from", "claude-code:sid-1"])
  // The prompt as typed: the engine reads whom it names.
  const input = JSON.parse(send.stdin!)
  expect(input.prompt).toBe("@chunlin-warehouse-claude 接口已经更新，请检查兼容性")
  expect(input.offered).toBeUndefined()
  // And where the session works, for a file picked from Claude Code's own list (`@.rn/…`).
  expect(input.cwd).toBe("/work/app")
  // What was sent leaves the box, so a later Enter doesn't send it again.
  box.text = "@chunlin-warehouse-claude 接口已经更新，请检查兼容性"
  await ran.clock.advance(100)
  expect(box.text).toBe("")
})

test("a duplicate receipt keeps its identity and clears the already sent input", async ($, on) => {
  const receipt = { send: true, ok: true, duplicate: true, text: "同一条消息刚才已经发过，这次没有再发。消息 ID 01M" }
  const ran = engine(on, { sent: JSON.stringify(receipt) })
  const r = await $.prompt.submit(composer("@chunlin-warehouse hi"))
  expect(r.drop).toBe(`Peerly：${receipt.text}`)
  box.text = "@chunlin-warehouse hi"
  await ran.clock.advance(100)
  expect(box.text).toBe("")
})

test("an old engine slow receipt keeps its prefix", async ($, on) => {
  const receipt = { send: true, ok: true, text: "已发出，正在送往 chunlin/api（消息 ID 01M），chunlin 那边还没确认收到" }
  const ran = engine(on, { sent: JSON.stringify(receipt) })
  const r = await $.prompt.submit(composer("@chunlin-warehouse hi"))
  expect(r.drop).toBe(`Peerly：${receipt.text}`)
  box.text = "@chunlin-warehouse hi"
  await ran.clock.advance(100)
  expect(box.text).toBe("")
})

test("an address file picked from Claude Code's own list goes to the engine as typed", async ($, on) => {
  const receipt = { send: true, ok: true, id: "01N", text: "✅ 已发出：chunlin / warehouse / 等待分配。上方“已阻止 / blocked”只表示未交给 AI。" }
  const ran = engine(on, { sent: JSON.stringify(receipt) })
  const picked = "@/Users/me/.claude/skills/reason-network/chunlin-warehouse.md  hi"
  expect((await $.prompt.submit(composer(picked))).drop).toBe(receipt.text)
  expect(JSON.parse(ran.find((x) => x.argv[2] === "send")!.stdin!).prompt).toBe(picked)
})

test("a failed send is said, not handed to the model", async ($, on) => {
  const receipt = { send: true, ok: false, text: "没有发出：@chunlin-warehouse 对应不止一个地址" }
  const ran = engine(on, { sent: JSON.stringify(receipt) })
  const r = await $.prompt.submit(composer("@chunlin-warehouse hi"))
  expect(r.drop).toBe(`Peerly：${receipt.text}`)
  // It stays in the box, to fix.
  box.text = "@chunlin-warehouse hi"
  await ran.clock.advance(100)
  expect(box.text).toBe("@chunlin-warehouse hi")
})

test("one that may have gone out leaves the box too, so it isn't sent again", async ($, on) => {
  const receipt = { send: true, ok: false, maybe_sent: true, text: "结果不确定：Peerly 没有及时说发送结果，消息可能已经发出" }
  const ran = engine(on, { sent: JSON.stringify(receipt) })
  const r = await $.prompt.submit(composer("@chunlin-warehouse hi"))
  expect(r.drop).toBe(`Peerly：${receipt.text}`)
  box.text = "@chunlin-warehouse hi"
  await ran.clock.advance(100)
  expect(box.text).toBe("")
})

test("every other prompt goes on as it is", async ($, on) => {
  const ran = engine(on, { sent: JSON.stringify({ send: false, ok: false, text: "" }) })
  expect((await $.prompt.submit(composer("@src/main.rs explain"))).text).toBe("@src/main.rs explain")
  expect((await $.prompt.submit(composer("hello"))).text).toBe("hello")
  // A teammate's message, another session's, a notification: never a send, whatever it starts with.
  for (const kind of ["peer", "task-notification", "sdk"] as const) {
    const r = await $.prompt.submit({ text: "@chunlin-warehouse hi", wait: false, origin: { kind } })
    expect(r.text).toBe("@chunlin-warehouse hi")
  }
  // Only the first two (starting with @) were asked about, from the composer.
  expect(ran.filter((x) => x.argv[2] === "send").length).toBe(1)
})

test("when the engine can't say at once, the prompt goes on as it is", async ($, on) => {
  engine(on, { sent: "not json" })
  for (const text of ["@chunlin hi", "@chunlin-warehouse-claude hi", "@somefile hi"]) {
    expect((await $.prompt.submit(composer(text))).text).toBe(text)
  }
})

test("a slash address is sent when the engine says so", async ($, on) => {
  const receipt = { send: true, ok: true, id: "01S", text: "已发送给 chunlin@laptop/warehouse-claude（消息 ID 01S）：已送达" }
  const ran = engine(on, { sent: JSON.stringify(receipt) })
  const text = "@chunlin/warehouse-claude 接口已经更新"
  const r = await $.prompt.submit(composer(text))
  expect(r.drop).toBe(`Peerly：${receipt.text}`)
  expect(JSON.parse(ran.find((x) => x.argv[2] === "send")!.stdin!).prompt).toBe(text)
})

test("when the engine can't say, a slash goes on, whoever it might name", async ($, on) => {
  engine(on, { sent: "not json" })
  // Only the engine's conclusion keeps a slash from the model, and here it gave none.
  for (const text of [
    "@types/node 的版本要升吗",
    "@types/node hi",
    "@anthropic-ai/sdk 怎么开 streaming",
    "@docker/Dockerfile",
    "@docker/Dockerfile 为什么失败",
    "@scripts/install",
    "@scripts/install 看一下",
    "@tests/e2e",
    "@chunlin/warehouse hi",
    "@chunlin/nope hi",
    "@chunlin@laptop/ hi",
    "@src/main.rs explain",
    "@src/ hi",
  ]) {
    expect((await $.prompt.submit(composer(text))).text).toBe(text)
  }
})

// rn50: what `at send` handed the daemon goes out whatever became of `at send`; handed to the model as well, it went
// twice. A slash too, which an engine that says nothing at once leaves for the model.
const mayHaveGone =
  (answers: { sent?: string; takes: number; stopped?: boolean }) =>
  async ($: Engine, on: On) => {
    const ran = engine(on, answers)
    for (const text of ["@chunlin/warehouse 帮我问下最近的规划", "@chunlin-warehouse hi"]) {
      const r = await $.prompt.submit(composer(text))
      expect(r.text).toBeUndefined()
      expect(r.drop?.startsWith("Peerly：结果不确定")).toBe(true)
      expect(r.drop).toContain("reason-network sent")
      box.text = text
      await ran.clock.advance(100)
      expect(box.text).toBe("")
    }
  }
test("a send stopped at its time may have gone: kept from the model, and out of the box", mayHaveGone({ stopped: true, takes: 60_000 }))
test("a send quiet after a while may have gone too", mayHaveGone({ sent: "", takes: 5_000 }))
test("a send that said what isn't a receipt after a while may have gone too", mayHaveGone({ sent: "not json", takes: 2_000 }))

test("a send that fails at once never got to the daemon: the prompt goes on as it is", async ($, on) => {
  engine(on, { stopped: true })
  for (const text of ["@chunlin/warehouse hi", "@types/node 的版本要升吗", "@chunlin hi"]) {
    expect((await $.prompt.submit(composer(text))).text).toBe(text)
  }
})
