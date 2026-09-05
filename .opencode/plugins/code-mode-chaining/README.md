# Code Mode Chaining

Local OpenCode V2 plugin that moves the composable built-in tools into Code Mode under `tools.opencode`, adds a system instruction directing operational tool use through Code Mode, and provides session-default JSON working state under `tools.state`.

Each aliased invocation receives a unique child call ID. Code Mode otherwise passes the outer `execute` call ID to every nested tool, which causes concurrent job-backed tools such as `shell` to collide in OpenCode's job registry.

It intentionally does not provide permanent memory, prompt injection, scheduling, or autonomous continuation.

## Compatibility

Requires OpenCode `0.0.0-beta-18414` or newer. Earlier V2 betas do not expose `ctx.location` or registry inspection through `ctx.tool`, so they cannot safely reuse the built-in executors.

## Development

```sh
bun install
bun run typecheck
bun run test
```
