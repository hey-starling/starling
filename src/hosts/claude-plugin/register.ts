// Reason Network for Claude Code: written by `reason-network setup`, removed by `reason-network setup --remove`.
// Typing `@chunlin` (or `@春林`, chunlin's nickname) at the start of the prompt finds chunlin in Claude Code's own list:
// one row a person (`春林（chunlin）`), as the address files the engine keeps in its skills folder. A prompt that starts
// with one is sent, the rest of it as typed, from this session, with no turn of the model; so is one that starts with
// an address typed out (`@chunlin/warehouse`, for the session working on that project). Every other prompt goes on as
// it is. This adds no rows of its own (they would come only beneath all of Claude Code's, out of sight), only why a
// teammate's name finds nothing. What is sent is the engine's to say (`reason-network at`): this only asks it.
import type { EngineInterface, Register } from "claude-code"

const ENGINE = "__ENGINE_EXE__"
export const BRAND = "Starling"

// A list is used as it is for this long, and after the engine couldn't give one (no daemon) none is asked for.
const FRESH_MS = 3_000
const QUIET_MS = 5_000
// A query in another script (`@春林`) is read by the engine once typing rests this long; one it didn't answer in time,
// not again for `QUIET_MS`.
const READ_MS = 150
const READ_TIMEOUT_MS = 3_000
// An `at send` that went on this long and said nothing (stopped at its time, say) may have handed the message over
// before it could: the daemon sends what it was handed. Not known then, and kept from the model, which would send it
// as well. One that failed sooner never got that far.
const UNSURE_AFTER_MS = 2_000
const UNSURE =
  `${BRAND}：结果不确定：发送没有说结果就停了，消息可能已经发出。请用 \`reason-network sent\` 查看，不要重发`

// A teammate with nothing to pick yet (`handle`, their name), and why.
type Waiting = { handle: string; hint: string }
type Receipt = { send: boolean; ok: boolean; duplicate?: boolean; maybe_sent?: boolean; text: string }

// This session as Reason Network knows it: what it sends from, and what replies come back to.
async function session($: EngineInterface) {
  return `claude-code:${await $.session.id()}`
}

// How well a query of ASCII alone finds a name, as the engine's `at::found` has it: `0` best, `undefined` not at all.
// By the name itself, and by how it sounds, dashes left out, from the start of a word (`chunlin` finds `chun-lin`).
function rankOf(name: string, query: string) {
  const [q, n] = [query.toLowerCase(), name.toLowerCase()]
  if (n.startsWith(q)) return 0
  if (n.includes(q)) return 1
  const sound = q.replace(/[^a-z0-9]/g, "")
  if (!sound) return undefined
  const ranks = sounded(n, sound)
  return ranks.length ? Math.min(...ranks) : undefined
}

// What is said where a query finds no pick, as the engine's `at::hints` has it: the teammates it names with nothing to
// pick (yet, or from here), and why. Never for a name of no teammate, or what looks like a file's path.
function hints(waiting: Waiting[], query: string): string[] {
  if (!query || /[/.]/.test(query)) return []
  return waiting.filter((w) => rankOf(w.handle, query) !== undefined).map((w) => w.hint).slice(0, 3)
}

// Whether `sound` reads in `name` from the start of one of its words, dashes and the like left out: to the end of a
// word (`2`), or into one (`3`).
function sounded(name: string, sound: string): number[] {
  const word = (c: string | undefined) => c !== undefined && /[a-z0-9]/.test(c)
  const found: number[] = []
  for (let i = 0; i < name.length; i++) {
    if (!word(name[i]) || word(name[i - 1])) continue
    let [at, got] = [i, 0]
    while (got < sound.length && at < name.length) {
      const c = name[at++]
      if (c === sound[got]) got++
      else if (word(c)) break
    }
    if (got === sound.length) found.push(word(name[at]) ? 3 : 2)
  }
  return found
}

export const register: Register = (on) => {
  // Teammates with nothing to pick (yet, or from this folder, off the network), and why.
  let list: { at: number; waiting: Waiting[] } | undefined
  // What the engine said of a query in another script lately, and until when it isn't asked again (it didn't answer).
  let read: { query: string; at: number; hints?: string[] } | undefined
  let unread = 0
  // Each key's asking, counted: one a later key came after doesn't read.
  let keys = 0
  let asking: Promise<void> | undefined

  on("prompt.autocomplete", { token: /^@/ }, async ($, e, next) => {
    const key = ++keys
    const engines = await next(e)
    // Only the name a prompt starts with is a send: nothing said of one further in.
    if (e.text.slice(0, e.start).trim() !== "") return engines
    const now = await $.clock.now()
    if (!list || now - list.at > FRESH_MS) {
      const typing = next.signal
      asking ??= (async () => {
        try {
          const ran = await $.process.run([ENGINE, "at", "list", "--from", await session($)], { timeoutMs: 5_000 })
          const v = JSON.parse(ran.stdout)
          list = { at: await $.clock.now(), waiting: v.waiting ?? [] }
          // Nobody to say anything of (no daemon, no team): don't ask again on every key for a while.
          if (!v.ok) list.at += QUIET_MS - FRESH_MS
        } catch {
          // A daemon that doesn't answer (or an engine that doesn't run) isn't waited on at every key either; a key
          // typed meanwhile (the asking was given up) asks again.
          list = typing?.aborted ? undefined : { at: now + QUIET_MS - FRESH_MS, waiting: [] }
        } finally {
          asking = undefined
        }
      })()
      await asking
    }
    const query = e.token.slice(1)
    const waiting = list?.waiting ?? []
    // A teammate is a row of Claude Code's own (their address file): only of a name that finds nobody, why.
    if (!waiting.length) return engines
    let said: string[] | undefined
    // Chinese (or anything but ASCII): the engine knows how its characters sound. Asked once typing rests, and not
    // again for a while when it didn't answer.
    if (/[^\x00-\x7f]/.test(query)) {
      const at = await $.clock.now()
      if (read?.query === query && at - read.at <= FRESH_MS) said = read.hints
      else if (at >= unread) {
        try {
          await $.clock.sleep(READ_MS, { signal: next.signal })
        } catch {
          return engines
        }
        // Another key came meanwhile: its own asking reads it.
        if (key !== keys) return engines
        try {
          const argv = [ENGINE, "at", "list", "--from", await session($), "--query", query]
          const v = JSON.parse((await $.process.run(argv, { timeoutMs: READ_TIMEOUT_MS })).stdout)
          said = v.picks?.length ? [] : (v.hints ?? [])
          read = { query, at: await $.clock.now(), hints: said }
        } catch {
          if (!next.signal?.aborted) unread = (await $.clock.now()) + QUIET_MS
        }
      }
      said ??= []
    }
    // A row that writes back what was typed, so taking it sends nothing.
    const why = said ?? hints(waiting, query)
    return {
      suggestions: [
        ...engines.suggestions,
        ...why.map((hint) => ({ text: e.token, label: BRAND, description: hint })),
      ],
    }
  })

  on("prompt.submit", async ($, e, next) => {
    // The person's own Enter only: never a teammate's message, a notification, a command or a hidden prompt.
    if (e.origin?.kind !== "composer" || e.command || e.isMeta || !e.text.trimStart().startsWith("@")) return next(e)
    // Where the session works: a file picked from Claude Code's own @ list (its desktop app lists address files) comes
    // in as `@` and its path from there.
    const input = JSON.stringify({ prompt: e.text, cwd: await $.session.cwd() })
    const argv = [ENGINE, "at", "send", "--from", await session($)]
    // A dropped prompt stays in the box: once it went out, or may have, it goes (so a later Enter doesn't send it
    // again); one that didn't stays, to fix.
    const gone = () =>
      $.clock.after(50, async () => {
        const box = await $.prompt.read()
        if (box.text.trim() === e.text.trim()) await $.prompt.fill({ text: "", mode: "replace" })
      })
    const started = await $.clock.now()
    let ran: { stdout: string; stderr: string } | undefined
    try {
      ran = await $.process.run(argv, { stdin: input, timeoutMs: 60_000 })
    } catch {
      // Stopped at its time, or it never ran: by how long it went on, below.
    }
    let r: Receipt | undefined
    try {
      r = ran && JSON.parse(ran.stdout)
    } catch {
      // No conclusion, as when it didn't run.
    }
    if (!r) {
      if ((await $.clock.now()) - started >= UNSURE_AFTER_MS) {
        gone()
        return { drop: UNSURE }
      }
      // No conclusion from the engine, and at once: it never got to the daemon, and what the prompt names is not ours
      // to judge (`@types/node`, `@chunlin/warehouse` alike). It goes on as it is.
      return next(e)
    }
    if (!r.send) return next(e)
    if (r.ok || r.maybe_sent) gone()
    return { drop: r.ok && !r.duplicate && r.text.startsWith("✅ 已发出：") ? r.text : `${BRAND}：${r.text}` }
  })
}
