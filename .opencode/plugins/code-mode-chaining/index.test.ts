import { describe, expect, test } from "bun:test"
import type { Context } from "@opencode-ai/plugin/effect/plugin"
import type { SessionHooks } from "@opencode-ai/plugin/effect/session"
import type { ToolDraft } from "@opencode-ai/plugin/effect/tool"
import type { Tool } from "@opencode-ai/schema/tool"
import { Effect, Schema } from "effect"
import plugin from "./index"

const builtins = [
  "shell",
  "read",
  "glob",
  "grep",
  "webfetch",
  "websearch",
  "edit",
  "patch",
  "write",
  "subagent",
]

type Registered = Tool.Info & { readonly id: string }

function effectiveName(tool: Tool.Info) {
  return tool.options?.namespace ? `${tool.options.namespace}_${tool.name}` : tool.name
}

async function setup() {
  const values = new Map<string, Schema.Json>()
  const tools = new Map<string, Registered>()
  const callIDs: string[] = []
  let contextHook: ((event: SessionHooks["context"]) => Effect.Effect<void>) | undefined
  for (const name of builtins) {
    const permission = ["edit", "patch", "write"].includes(name) ? "edit" : undefined
    const tool: Tool.Info = {
      name,
      description: `${name} tool`,
      input: Schema.Struct({ value: Schema.optionalKey(Schema.String) }),
      output: Schema.Struct({ name: Schema.String }),
      options: { codemode: false, ...(permission ? { permission } : {}) },
      execute: (_input, context) =>
        Effect.sync(() => {
          callIDs.push(context.id)
          return { output: { name } }
        }),
    }
    tools.set(name, { ...tool, id: name })
  }

  const draft: ToolDraft = {
    list: () => Array.from(tools.values()),
    get: (id) => tools.get(id),
    add: (tool) => {
      const id = effectiveName(tool)
      tools.set(id, { ...tool, id })
    },
    update: () => undefined,
    remove: (id) => void tools.delete(id),
  }

  const context = {
    location: {
      directory: "/workspace/project",
      project: { id: "project", directory: "/workspace/project", canonical: "/workspace/project" },
    },
    storage: {
      get: (key: string) => Effect.succeed(values.get(key)),
      set: (key: string, value: Schema.Json) => Effect.sync(() => void values.set(key, value)),
      remove: (key: string) => Effect.sync(() => void values.delete(key)),
      scan: ({ prefix, after, limit = 100 }: { prefix: string; after?: string; limit?: number }) =>
        Effect.sync(() => ({
          entries: Array.from(values.entries())
            .filter(([key]) => key.startsWith(prefix) && (after === undefined || key > after))
            .sort(([left], [right]) => left.localeCompare(right))
            .slice(0, limit)
            .map(([key, value]) => ({ key, value })),
        })),
    },
    tool: {
      transform: (callback: (value: ToolDraft) => void) =>
        Effect.sync(() => {
          callback(draft)
          return { dispose: Effect.void }
        }),
    },
    session: {
      hook: (name: string, callback: (event: SessionHooks["context"]) => Effect.Effect<void>) =>
        Effect.sync(() => {
          if (name === "context") contextHook = callback
          return { dispose: Effect.void }
        }),
    },
  } as unknown as Context

  await Effect.runPromise(Effect.scoped(plugin.effect(context)))
  return { tools, values, contextHook, callIDs }
}

function invocation(sessionID: string) {
  return {
    sessionID,
    agent: "build",
    messageID: "message",
    id: "call",
    progress: () => Effect.void,
  } as never
}

function run(tool: Registered | undefined, input: unknown, sessionID = "session-a") {
  if (!tool) throw new Error("Tool was not registered")
  return Effect.runPromise(tool.execute(input, invocation(sessionID)))
}

describe("code-mode-chaining plugin", () => {
  test("moves composable built-ins into Code Mode", async () => {
    const { tools } = await setup()
    for (const name of builtins) {
      const alias = tools.get(`opencode_${name}`)
      const permission = ["edit", "patch", "write"].includes(name) ? "edit" : name
      expect(alias?.options).toMatchObject({ namespace: "opencode", codemode: true, permission })
      expect(await run(alias, {})).toMatchObject({ output: { name } })
      expect(tools.has(name)).toBe(false)
    }
  })

  test("gives concurrent aliases unique child call IDs", async () => {
    const { tools, callIDs } = await setup()
    await Promise.all([run(tools.get("opencode_shell"), {}), run(tools.get("opencode_shell"), {})])
    expect(callIDs).toHaveLength(2)
    expect(new Set(callIDs).size).toBe(2)
    expect(callIDs.every((id) => id.startsWith("call:"))).toBe(true)
  })

  test("instructs the model to use Code Mode chaining", async () => {
    const { contextHook } = await setup()
    if (!contextHook) throw new Error("Context hook was not registered")
    const event = { system: [] } as unknown as SessionHooks["context"]
    await Effect.runPromise(contextHook(event))
    expect(event.system).toHaveLength(1)
    expect(event.system[0]?.text).toContain("`execute`")
    expect(event.system[0]?.text).toContain("`tools.opencode`")
    expect(event.system[0]?.text).toContain("`tools.state`")
    expect(event.system[0]?.text).toContain("`Promise.allSettled`")
  })

  test("persists isolated session state and shared workspace state", async () => {
    const { tools } = await setup()
    const set = tools.get("state_set")
    const get = tools.get("state_get")
    const list = tools.get("state_list")
    const remove = tools.get("state_delete")

    await run(set, { key: "review/result", value: { count: 2 } }, "session-a")
    expect(await run(get, { key: "review/result" }, "session-a")).toMatchObject({
      output: { found: true, value: { count: 2 } },
    })
    expect(await run(get, { key: "review/result" }, "session-b")).toMatchObject({
      output: { found: false },
    })

    await run(set, { scope: "workspace", key: "shared/result", value: [1, 2] }, "session-a")
    expect(await run(get, { scope: "workspace", key: "shared/result" }, "session-b")).toMatchObject({
      output: { found: true, value: [1, 2] },
    })
    expect(await run(list, { scope: "workspace", prefix: "shared/" }, "session-b")).toMatchObject({
      output: { entries: [{ key: "shared/result", value: [1, 2] }] },
    })
    expect(await run(remove, { scope: "workspace", key: "shared/result" }, "session-b")).toMatchObject({
      output: { deleted: true },
    })
    expect(await run(get, { scope: "workspace", key: "shared/result" }, "session-a")).toMatchObject({
      output: { found: false },
    })
  })

  test("rejects oversized state values", async () => {
    const { tools } = await setup()
    await expect(run(tools.get("state_set"), { key: "large", value: "x".repeat(256 * 1024) })).rejects.toThrow(
      "maximum is 262144 bytes",
    )
  })
})
