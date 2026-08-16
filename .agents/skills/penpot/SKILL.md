---
name: penpot
description: Use when working with the Spatula Penpot design file (Screens + Design System) or any Penpot design task — reading/mutating shapes, boards, components, variants, design tokens, or exporting visuals. Teaches the correct way to invoke the Penpot MCP tools, including the critical rule that Penpot plugin globals (`penpot`, `penpotUtils`, `storage`) only exist inside `tools.penpot.execute_code`, never in the outer interpreter.
---

# Penpot MCP Skill

The Penpot MCP server (`tools.penpot.*`) drives the live `Spatula` Penpot file
(file id `6f06cb60-262a-804c-8008-6b0ab3f27209`, pages `Screens` and
`Design System`). The design file is the authoritative source for the launcher's
visual language; keep it synchronized with the native egui implementation.

## The one rule that matters: execution contexts

There are **two distinct interpreters** and mixing them up is the most common
failure:

1. **Outer interpreter** (the code you write as the `execute` tool's body). It
   only knows `tools.*` and plain JS. It does **NOT** have `penpot`,
   `penpotUtils`, or `storage`.
2. **Penpot plugin context** (the code string you pass to
   `tools.penpot.execute_code`). This is where `penpot`, `penpotUtils`, and
   `storage` live, plus the full Penpot Plugin API.

Correct pattern — pass a **code string**, wrap in `await`:

```js
return await tools.penpot.execute_code({
  code: "return JSON.stringify(penpotUtils.getPages());",
});
```

Wrong patterns (fatal):

```js
// ❌ Writing plugin code directly in the outer interpreter
return penpotUtils.getPages();   // "Unknown identifier 'penpotUtils'"
return typeof penpot;            // "undefined"

// ❌ Forgetting await on the tool call
return tools.penpot.execute_code({ code: "return 1;" }); // unresolved promise
```

If `penpot` / `penpotUtils` / `storage` report as `undefined`, you are writing
code in the wrong interpreter — move it into a `code` string.

## Response wrapping

`execute_code` returns `{ result, log }`. `result` is the plugin's returned
value; `log` is captured console output. Always `JSON.stringify` on the plugin
side so the string survives transport, then parse on the outer side:

```js
const r = await tools.penpot.execute_code({
  code: "return JSON.stringify({ pages: penpotUtils.getPages() });",
});
const data = JSON.parse(r.result);
```

`result` preserves the plugin's return type — a string stays a string, a bare
object comes back as an object, a number as a number — so `JSON.parse` is only
valid when the plugin explicitly returned a string. `execute_code` can be
flaky: a valid call occasionally comes back with an empty `result`/`log` and no
error. Keep plugin code simple and single-purpose so an empty result is easy to
recognize and re-run once.

## Tool reference

| Tool                            | Purpose                                                                              |
| ------------------------------- | ------------------------------------------------------------------------------------ |
| `tools.penpot.execute_code`     | Run arbitrary JS in the plugin context (shapes, library, tokens). The workhorse.     |
| `tools.penpot.high_level_overview` | Canonical API doc. Read it (once per session) before working with the plugin API.  |
| `tools.penpot.penpot_api_info`  | Fetch docs for a specific type/member, e.g. `{ type: "VariantContainer" }`.          |
| `tools.penpot.export_shape`     | Export a shape to PNG or SVG (`shapeId: 'selection' | 'page' | <id>`, `format`, `mode`). |

There are only these four tools; everything else is done through `execute_code`
using `penpot` + `penpotUtils`.

## Getting oriented

```js
// Current file + pages
const r = await tools.penpot.execute_code({ code: `
  return JSON.stringify({
    file: penpot.currentFile ? penpot.currentFile.name : null,
    pages: penpotUtils.getPages(),
  });
`});

// Structure of a page (depth 2-3 is enough to find boards/components)
const s = await tools.penpot.execute_code({ code: `
  const ds = penpotUtils.getPageByName('Design System');
  return JSON.stringify(penpotUtils.shapeStructure(ds.root, 3));
`});
```

`penpotUtils.shapeStructure` is the quickest overview but can occasionally
return null even on valid input. When it does, walk the tree manually with a
recursive `(s.children || []).forEach(...)` over `board.children` — this is the
robust fallback and returns the same name/type/id/geometry fields.

## Finding things

Use `penpotUtils.findShape`/`findShapes` with predicates (name, type, component
instance, variant container). Useful predicates:

- Name: `(s.name||'').toLowerCase().includes('button')`
- Component instance: `s.componentInstance && s.componentInstance.componentId`
- Variant container: `typeof s.isVariantContainer === 'function' && s.isVariantContainer()`
- Main component: `typeof s.isMainComponent === 'function' && s.isMainComponent()`

```js
const r = await tools.penpot.execute_code({ code: `
  const ds = penpotUtils.getPageByName('Design System');
  const comps = penpotUtils.findShapes(
    s => s.componentInstance && (s.name||'').toLowerCase().includes('button'), ds);
  return JSON.stringify(comps.map(c => c.name));
`});
```

## Library (components, colors, tokens)

The local library is `penpot.library.local`:

```js
const r = await tools.penpot.execute_code({ code: `
  const lib = penpot.library.local;
  const comps = lib.components.map(c => ({ name: c.name, mainId: c.mainInstance().id }));
  const colors = lib.colors.map(c => ({ name: c.name, color: c.color }));
  return JSON.stringify({ comps, colors });
`});
```

Inspect a component's main instance (fills, strokes, radius, tokens):

```js
const r = await tools.penpot.execute_code({ code: `
  const btn = penpot.library.local.components.find(c => c.name === 'Primary');
  const main = btn.mainInstance();
  return JSON.stringify({
    fills: main.fills.map(f => ({ color: f.fillColor, opacity: f.fillOpacity })),
    strokes: main.strokes.map(s => ({ color: s.strokeColor, width: s.strokeWidth })),
    radius: main.borderRadius,
    tokens: main.tokens,
  });
`});
```

Tokens: `lib.tokens.sets[]`, each with `.tokens` (name/type/value/resolvedValue)
and `.active`. Inspect with `penpotUtils.tokenOverview()` or `findTokenByName`.
Apply with `shape.applyToken(token, props)`; application is async (~100ms).

## Variants (component state modeling)

Variant containers group components along named property axes (e.g. `State`:
Default/Hover/Pressed). Prefer the helper:

```js
const r = await tools.penpot.execute_code({ code: `
  const [d, h, p] = mainInstances.slice(0, 3); // your main component instances
  const container = penpotUtils.createVariantContainer([
    { shape: d, properties: { State: 'Default' } },
    { shape: h, properties: { State: 'Hover' } },
    { shape: p, properties: { State: 'Pressed' } },
  ]);
  return JSON.stringify(container ? container.id : null);
`});
```

Low-level order if the helper is insufficient: `createVariantFromComponents` →
`renameProperty(0, name)` → `addProperty()`/`renameProperty` → `setVariantProperty`
per component. Adding a variant to an existing group: append the main instance
into the container, position it, then `setVariantProperty`.

## `storage` — persistent scratch across calls

`storage` is a plugin-context object that survives between `execute_code` calls
within the session. Use it to cache lookups (shape ids, component refs) instead
of re-querying every call:

```js
const a = await tools.penpot.execute_code({ code: `
  storage.primaryId = '4dda946b-bea8-8010-8008-6b0bd6b1f29e';
  return 'set';
`});
const b = await tools.penpot.execute_code({ code: `
  return JSON.stringify(storage.primaryId);
`});
```

## Mutating shapes

Follow the Penpot plugin rules (see `high_level_overview`): write `x`/`y`
directly, `resize(w, h)` for size, replace `fills`/`strokes` arrays wholesale
(arrays are read-only), re-parent via `appendChild`/`insertChild`, and fix
layout via flex/grid properties. After applying tokens wait ~100ms. Avoid
`remove()` for reparenting.

Prefer `penpotUtils.addFlexLayout(container, dir)` over `board.addFlexLayout()`
to attach a flex layout: the helper preserves child order, so children render
in the order they are appended. Use `container.appendChild(child)` for flex
containers (appends at the visual end) and `insertChild(index, child)` when you
need an explicit position. To hand-position one child inside a layout board,
set `child.layoutChild.absolute = true` before writing `x`/`y`.

Flex layouts do not always re-compute child positions after structural changes
(reordering children, resizing the container, changing `justifyContent`); stale
or hybrid positions can persist. Force a re-layout by toggling
`flex.dir = 'row'` then back to `'column'`, then re-read.

## Coordinates and layout geometry

All coordinates are expressed in one of three frames — never mix them when
computing margins, gaps, or centering offsets:

| Property         | Meaning                                      | Writable |
| ---------------- | -------------------------------------------- | -------- |
| `x`, `y`         | Absolute position in the page                | yes      |
| `width`, `height` | Size (change via `resize(w, h)`)            | no       |
| `parentX`, `parentY` | Position relative to the direct parent   | no       |
| `boardX`, `boardY` | Position relative to the enclosing board   | no       |

- `shape.bounds` (read-only `{ x, y, width, height }`) and `shape.center`
  (read-only `{ x, y }`) give frame geometry without summing child rects and
  without float-noise rounding; round values before diffing.
- Reorder with z-order methods (`setParentIndex(i)`, `bringToFront()`,
  `sendToBack()`, `bringForward()`, `sendBackward()`) instead of re-appending
  via `appendChild` when order matters.
- To verify centering of a stack, compute the top and bottom margins from the
  stack extent and the region extent in the SAME frame (prefer `parentY`
  relative to a shared board).

## Exporting a visual for review

`export_shape` returns the image as an MCP content-block attachment, which the
code-mode harness flattens to `"[N image attached to the result]"` — not readable
text for a non-vision model. The real bytes are persisted as a base64 `data:`
URI in the opencode session DB's tool part state. Recover them with the
`tempfile` MCP server (`mcp/tempfile.mjs` in this repo, registered in
user-level opencode config, `tools.tempfile.*`). The export must run before
the extract; the extract does not trigger an export itself.

```js
await tools.penpot.export_shape({ shapeId: "selection" }); // or a board id
const saved = await tools.tempfile.extract_latest_attachment({
  mimePrefix: "image/png",
  filename: "onboarding-storage.png",
});
// saved.path → /tmp/opencode/onboarding-storage.png (a real object; no JSON.parse)
```

`extract_latest_attachment` scans `opencode-stable.db` for the most recent
matching image attachment and writes it under the temp base dir (`/tmp/opencode`
via `TEMP_MCP_DIR`). Pass `sessionId` to scope the search to a session. Then
describe it with the vision skill:
`.agents/skills/minimax-vision/scripts/vision-describe.py <saved.path>`.
`penpot.generateMarkup` returns SVG as a string for programmatic checks, but its
font references (Work Sans/Laila) are name-only, so prefer the PNG route for
visual review.

## Design-to-code (temporary reference only)

`penpot.generateMarkup(selection, { type: 'html' | 'svg' })` and
`penpot.generateStyle(selection, { type: 'css', withPrelude, includeChildren })`
produce a one-shot, structured dump of geometry, spacing, and colors — useful
for extracting exact values (padding, gap, margins, sizes) without many
per-shape queries. Treat it as a temporary, non-committed iteration aid when
porting to the native egui implementation.

Limits:
- The HTML/CSS output does not port directly to egui (flexbox vs
  immediate-mode `ui.horizontal`/`ui.vertical`); use it as a value reference,
  not portable code.
- Font references (Work Sans/Laila) are name-only and do not resolve to files.

AGENTS.md repository rule: never add exported HTML prototypes or duplicate
static design specifications to the repository. Temporary output stays out of
the repo.

## Reference files

- `references/api-quick-ref.md` — verified Penpot Plugin API quick reference:
  shape types, properties, flex/grid layout, `layoutChild`, library.
- `references/patterns.md` — reusable layout recipes: centered column stacks,
  centered rows/buttons, cards, grid layouts.

## Project context (Spatula)

- File: `Spatula` (`6f06cb60-262a-804c-8008-6b0ab3f27209`).
- Pages: `Screens` (authoritative screen reference), `Design System`.
- Design System components (local library `Spatula`, 10 components):
  `Primary`, `Secondary`, `Danger`, `Settings icon button`, `Account identity`,
  `Active`, `Indeterminate`, and three logo variants. None are variant
  containers today.
- Color tokens (`Spatula Core` set): background `#101313`, surface `#181C1C`,
  surface-high `#1F2424`, ink `#F7F3E8`, muted `#AAA9A2`, faint `#777972`,
  lime `#D7F56D`, lime-ink `#18200B`, rust `#E77B52`, success `#6CDB9A`,
  danger `#FF8D7C`. Radius tokens sm 8 / md 12 / lg 18 / xl 20. No state/hover
  tokens exist yet; buttons are single-state and do not bind fills to tokens.

## Workflow

1. Read `high_level_overview` once per session (skip if recently read).
2. Orient: current file/pages, then `shapeStructure` on the relevant page.
3. Locate shapes/components/tokens with `findShapes` + predicates.
4. Inspect before mutating (fills, strokes, tokens, layout).
5. Mutate via `execute_code`; prefer `penpotUtils` helpers (`addFlexLayout`).
6. Verify by re-reading the mutated shape, exporting a visual (see
   "Exporting a visual for review"), or dumping values with
   `generateStyle`/`generateMarkup` (see "Design-to-code").
7. For design-system edits, keep the native egui implementation in sync and
   honor the size constraints (1100x720 default, 700x640 minimum).

See `references/api-quick-ref.md` and `references/patterns.md` for the API
surface and reusable layout recipes.
