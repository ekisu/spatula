import { Plugin } from "@opencode-ai/plugin/effect"
import { Tool } from "@opencode-ai/schema/tool"
import { Effect, Schema } from "effect"

const NAMESPACE = "opencode"
const STATE_NAMESPACE = "state"
const MAX_KEY_LENGTH = 512
const MAX_VALUE_BYTES = 256 * 1024
const MINIMUM_VERSION = "0.0.0-beta-18414"
const ENABLED = false
const SYSTEM_INSTRUCTION = [
  "Use Code Mode's `execute` tool for all shell, file, search, web, edit, and subagent operations.",
  "The composable OpenCode tools are available inside Code Mode under `tools.opencode`; chain dependent calls with `await` and independent calls with `Promise.all`.",
  "Use `Promise.allSettled` or per-call catches for best-effort or speculative calls where one failure should not cancel the rest.",
  "Use `tools.state` only for JSON working data that must survive a later Code Mode execution, defaulting to session scope.",
  "Prefer one Code Mode execution for related operations, filter large intermediate results in code, and return only the compact result needed in context.",
].join("\n")

const composableTools = [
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
] as const

const StateScope = Schema.Literals(["session", "workspace"])
const StateKey = Schema.String.annotate({
  description: `State key. Must be non-empty and at most ${MAX_KEY_LENGTH} characters.`,
})

const ScopedKey = {
  scope: Schema.optionalKey(StateScope).annotate({
    description: 'State scope. Defaults to "session"; use "workspace" only to share data across sessions.',
  }),
  key: StateKey,
}

const Entry = Schema.Struct({
  key: Schema.String,
  value: Schema.Json,
})

function invalidKey(key: string) {
  if (key.length === 0) return "State key must not be empty."
  if (key.length > MAX_KEY_LENGTH) return `State key exceeds ${MAX_KEY_LENGTH} characters.`
  if (key.includes("\0")) return "State key must not contain NUL characters."
}

function valueBytes(value: Schema.Json) {
  return Buffer.byteLength(JSON.stringify(value), "utf8")
}

export default Plugin.define({
  id: "opencode.code-mode-chaining",
  effect: Effect.fn("CodeModeChaining.Plugin")(function* (ctx) {
    if (!ENABLED) return

    if (!ctx.location) {
      return yield* Effect.die(
        new Error(`Code Mode Chaining requires OpenCode ${MINIMUM_VERSION} or newer (found ${ctx.app.version}).`),
      )
    }
    const workspace = encodeURIComponent(ctx.location.workspaceID ?? ctx.location.directory)
    let childCallIndex = 0
    const prefix = (scope: "session" | "workspace" | undefined, sessionID: string) =>
      scope === "workspace" ? `v1/workspace/${workspace}/` : `v1/session/${sessionID}/`

    yield* ctx.tool
      .transform((draft) => {
        if (!draft.get) {
          throw new Error(`Code Mode Chaining requires OpenCode ${MINIMUM_VERSION} or newer.`)
        }
        for (const name of composableTools) {
          const existing = draft.get(name)
          if (!existing) continue
          const { id: _id, ...definition } = existing
          const execute = definition.execute
          draft.add({
            ...definition,
            // Nested tools otherwise inherit the outer execute call ID, but job-backed tools require unique keys.
            execute: (input, context) =>
              execute(input, {
                ...context,
                id: Tool.CallID.make(`${context.id}:${childCallIndex++}`),
              }),
            options: {
              ...definition.options,
              namespace: NAMESPACE,
              codemode: true,
              permission: definition.options?.permission ?? name,
            },
          })
          draft.remove(name)
        }

        draft.add({
          name: "get",
          description: "Read durable JSON working state saved by Code Mode chaining.",
          input: Schema.Struct(ScopedKey),
          output: Schema.Struct({
            found: Schema.Boolean,
            value: Schema.optionalKey(Schema.Json),
          }),
          options: { namespace: STATE_NAMESPACE, codemode: true, permission: "state_read" },
          execute: ({ scope, key }, context) => {
            const error = invalidKey(key)
            if (error) return Effect.fail(new Tool.Error({ message: error }))
            return ctx.storage.get(prefix(scope, context.sessionID) + key).pipe(
              Effect.map((value) => ({
                output: value === undefined ? { found: false } : { found: true, value },
              })),
            )
          },
        })

        draft.add({
          name: "set",
          description:
            "Save durable JSON working state for later Code Mode calls. Session scope is the default; this is not permanent memory or a secret store.",
          input: Schema.Struct({
            ...ScopedKey,
            value: Schema.Json.annotate({ description: "JSON value to store." }),
          }),
          output: Schema.Struct({ stored: Schema.Boolean, bytes: Schema.Number }),
          options: { namespace: STATE_NAMESPACE, codemode: true, permission: "state_write" },
          execute: ({ scope, key, value }, context) => {
            const error = invalidKey(key)
            if (error) return Effect.fail(new Tool.Error({ message: error }))
            const bytes = valueBytes(value)
            if (bytes > MAX_VALUE_BYTES) {
              return Effect.fail(
                new Tool.Error({ message: `State value is ${bytes} bytes; maximum is ${MAX_VALUE_BYTES} bytes.` }),
              )
            }
            return ctx.storage
              .set(prefix(scope, context.sessionID) + key, value)
              .pipe(Effect.as({ output: { stored: true, bytes } }))
          },
        })

        draft.add({
          name: "delete",
          description: "Delete one JSON value from Code Mode working state.",
          input: Schema.Struct(ScopedKey),
          output: Schema.Struct({ deleted: Schema.Boolean }),
          options: { namespace: STATE_NAMESPACE, codemode: true, permission: "state_write" },
          execute: ({ scope, key }, context) => {
            const error = invalidKey(key)
            if (error) return Effect.fail(new Tool.Error({ message: error }))
            const storageKey = prefix(scope, context.sessionID) + key
            return Effect.gen(function* () {
              const existing = yield* ctx.storage.get(storageKey)
              if (existing !== undefined) yield* ctx.storage.remove(storageKey)
              return { output: { deleted: existing !== undefined } }
            })
          },
        })

        draft.add({
          name: "list",
          description: "List JSON working-state entries by key prefix with cursor pagination.",
          input: Schema.Struct({
            scope: ScopedKey.scope,
            prefix: Schema.optionalKey(Schema.String).annotate({ description: "Key prefix. Defaults to all keys." }),
            after: Schema.optionalKey(Schema.String).annotate({ description: "Cursor returned by a previous call." }),
            limit: Schema.optionalKey(Schema.Number).annotate({ description: "Page size from 1 to 100; defaults to 100." }),
          }),
          output: Schema.Struct({
            entries: Schema.Array(Entry),
            next: Schema.optionalKey(Schema.String),
          }),
          options: { namespace: STATE_NAMESPACE, codemode: true, permission: "state_read" },
          execute: ({ scope, prefix: requestedPrefix = "", after, limit }, context) => {
            if (requestedPrefix.length > MAX_KEY_LENGTH) {
              return Effect.fail(new Tool.Error({ message: `State prefix exceeds ${MAX_KEY_LENGTH} characters.` }))
            }
            const base = prefix(scope, context.sessionID)
            const pageSize = Math.min(Math.max(Math.floor(limit ?? 100), 1), 100)
            return ctx.storage
              .scan({
                prefix: base + requestedPrefix,
                after: after === undefined ? undefined : base + after,
                limit: pageSize,
              })
              .pipe(
                Effect.map((page) => ({
                  output: {
                    entries: page.entries.map((entry) => ({
                      key: entry.key.slice(base.length),
                      value: entry.value,
                    })),
                    ...(page.next === undefined ? {} : { next: page.next.slice(base.length) }),
                  },
                })),
              )
          },
        })
      })
      .pipe(Effect.orDie)

    yield* ctx.session.hook("context", (event) =>
      Effect.sync(() => {
        event.system.push({ type: "text", text: SYSTEM_INSTRUCTION })
      }),
    )
  }),
})
