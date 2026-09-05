---
name: Code Mode Chaining
description: Chain OpenCode tools and subagents programmatically in Code Mode, with session-scoped JSON state between calls.
---

# Code Mode Chaining

Use Code Mode when a task benefits from sequential calls, parallel fan-out, filtering, or retaining structured working data between calls.

Composable built-in tools are available under `tools.opencode`, including `shell`, `read`, `glob`, `grep`, `webfetch`, `websearch`, `edit`, `patch`, `write`, and `subagent`. Their direct variants are intentionally removed, and their original permissions and behavior are retained. Use Code Mode's `execute` tool for these operations.

Use ordinary JavaScript values within one execution:

```js
const entries = await tools.opencode.glob({ pattern: "src/**/*.ts" })
const files = entries.filter((entry) => entry.type === "file").map((entry) => entry.path)
const matches = await Promise.all(
  files.slice(0, 20).map((path) => tools.opencode.grep({ path, pattern: "TODO|FIXME" })),
)
return matches
```

Use `tools.state` only when structured data must survive a later Code Mode call, turn, compaction, or service restart:

```js
await tools.state.set({ key: "review/matches", value: matches })
const saved = await tools.state.get({ key: "review/matches" })
return saved.found ? saved.value : []
```

State defaults to the current session. Set `scope: "workspace"` only when multiple sessions in the same checkout should share the value. Do not store credentials, secrets, or long-term behavioral instructions.

Run independent subagents in parallel when their work does not overlap:

```js
const reviews = await Promise.all([
  tools.opencode.subagent({
    agent: "explore",
    description: "Review implementation",
    prompt: "Inspect the implementation for correctness.",
  }),
  tools.opencode.subagent({
    agent: "general",
    description: "Review test coverage",
    prompt: "Identify important missing tests.",
  }),
])
return reviews.map((review) => review.output)
```

`Promise.all` is fail-fast: one rejected call interrupts the execution and pending siblings. Use `Promise.allSettled` or catch individual calls when missing files, unavailable services, or other partial failures are acceptable.

Use `background: true` only when the parent can do independent work. OpenCode will send the parent a completion message. Continue a retained child by passing its `sessionID` to a later subagent call.

Return a compact final value from Code Mode. Filter large intermediate results before returning them to the model.
