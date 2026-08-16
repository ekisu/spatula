---
name: Penpot to egui
description: Translate the authoritative Spatula Penpot design into native egui layouts and verify visual parity. Use for Penpot inspection, design measurements, design-to-code mapping, and keeping Penpot synchronized with the implementation.
metadata:
  opencode/slash: "true"
---

# Penpot to egui

Use this workflow when implementing or changing Spatula UI from Penpot. This
skill covers the design handoff. Load the `egui-layout` skill for general egui,
Taffy, responsive layout, sizing, and inspection practices.

## Sources of truth

1. Read `AGENTS.md` and the relevant code before editing.
2. Load the `penpot` skill and inspect the live `Spatula` file. Do not infer the
   current design from old screenshots.
3. Use the `Screens` page for complete screen composition and the `Design System`
   page for reusable colors, typography, controls, and tokens.
4. Preserve product and security behavior from the repository when it constrains
   the visual design.
5. Treat generated Penpot HTML/CSS as temporary measurement evidence only. Never
   commit it or translate it mechanically.

Penpot defines intended composition and visual geometry. Rust defines native
behavior, security constraints, and operation state.

## Inspect the design

Before writing Rust, identify the relevant screen board and design-system
components. Record layout semantics rather than a flat list of coordinates:

- Parent direction and containment.
- Parent padding and child gaps.
- Main-axis distribution and cross-axis alignment.
- Each child's fixed, fill, content-sized, or bounded behavior.
- Text wrapping and truncation behavior.
- Paint stacking and clipping boundaries.
- Differences between the default and minimum boards.

Use Penpot's relative geometry (`parentX`, `parentY`, or bounds in a shared
frame) when calculating gaps and padding. Never subtract coordinates expressed
in different frames.

Prefer expressing the parent relationship in Rust over reproducing every
child's absolute `x` and `y`. Load `egui-layout` for the corresponding Taffy
patterns and native-egui ownership rules.

## Translate the design

1. Reuse existing Rust colors, fonts, button helpers, frames, and painter
   conventions when they represent the same design-system element.
2. Translate Penpot containers into semantic rows, columns, grids, or true
   overlays before assigning dimensions.
3. Preserve fixed dimensions for controls and intentional visual anchors.
4. Give text the wrapping or truncation behavior visible in Penpot.
5. Derive responsive changes from the two Penpot viewport boards rather than
   inventing a separate narrow design.
6. Keep paint order and clipping consistent with the Penpot layer structure.

Do not duplicate static Penpot specifications in repository documentation. The
live design remains authoritative; code should contain only the values needed
to render it.

## Synchronization

When implementing an existing Penpot design, change the Rust implementation and
leave Penpot authoritative. When intentionally changing the interface, update
Penpot and Rust in the same task unless product or security constraints require
the code behavior to lead.

Do not commit exported HTML prototypes, generated CSS, or screenshot-based
specifications. Temporary exports belong under `/tmp/opencode`.

## Parity verification

Load `egui-layout` and use the live egui inspector at both required viewports:

- Default: `1100x720`.
- Minimum: `700x640`.

Compare geometry in the same coordinate frame. Verify:

- Outer bounds, padding, gaps, and alignment.
- Text line count, wrapping, and truncation.
- Typography, colors, radius, borders, and opacity.
- Paint stacking and clipping.
- Control size and placement.
- Modal fit at the minimum viewport.

If parity is uncertain, query Penpot geometry and egui widget bounds rather than
adding speculative offsets. Correct the parent relationship first.

For UI-only verification, do not click install, repair, update, authentication,
or launch actions.

## Completion criteria

- The implementation reflects the current Penpot screen and design system.
- General layout choices follow the `egui-layout` skill.
- Default and minimum viewports have been visually inspected.
- Native interaction and operation behavior is unchanged unless requested.
- Penpot and implementation remain synchronized.
- Formatting, compilation, linting, relevant tests, and diff checks pass, or a
  concrete tooling failure is reported.
