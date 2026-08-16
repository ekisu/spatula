---
name: egui Layout
description: Build maintainable responsive native egui interfaces with egui_taffy. Use for rows, columns, grids, sizing, wrapping, overlays, cards, modal internals, breakpoints, and visual layout debugging, whether or not Penpot is involved.
metadata:
  opencode/slash: "true"
---

# egui Layout

Use this skill for general layout work in Spatula. It is independent of Penpot;
when a task uses the authoritative design file, load `penpot-egui` as well.

## Layout ownership

Choose the narrowest appropriate owner for each layer:

| Concern | Owner |
| --- | --- |
| Application shell, `Panel`, `CentralPanel`, modal placement | Native egui |
| Flow, rows, columns, gaps, padding, alignment, flexible sizing | `egui_taffy` |
| Modal internals and card internals | `egui_taffy` inside native egui |
| Backgrounds, artwork, borders, icons, progress graphics | Native painter or `Frame` |
| Exact button and custom-widget interaction rectangles | Native egui widget allocation |
| Genuinely anchored or floating overlays | Native egui placement, then Taffy inside the assigned rect |

Do not replace native shell primitives merely to maximize Taffy usage. Do not
use manual cursor arithmetic for ordinary layout merely because a painter is
also involved.

## Model the relationship

Start by describing the component as a container tree:

- Row for horizontal flow.
- Column for vertical flow.
- Grid when repeated items share aligned tracks in both axes.
- Absolute or anchored overlay only when the element is genuinely independent
  of normal flow.
- Fixed child for controls and intentional anchors.
- Flexible child for content that absorbs remaining space.
- Content-sized child only when intrinsic measurement is desired.

Express parent relationships instead of computing child positions manually.

Common Taffy properties:

| Intent | Taffy |
| --- | --- |
| horizontal / vertical flow | `flex_direction` |
| main-axis distribution | `justify_content` |
| cross-axis alignment | `align_items` |
| space between children | `gap` |
| container inset | `padding` |
| child separation from siblings | `margin` |
| fill remaining space | `flex_grow: 1`, `flex_basis: length(0)` |
| fixed size | `size: length(...)`, usually `flex_shrink: 0` |
| content size | `auto()` |
| full assigned size | `percent(1.0)` |

Use a grid only when track alignment matters across rows or columns. Prefer a
row or column for one-dimensional flow.

## Root rectangle rule

`egui_taffy::with_allocated_rect` constrains size but can still inherit egui's
current cursor origin. For a top-level overlay or previously allocated region,
enter that rectangle first, then reserve its available space:

```rust
let (rect, _) = ui.allocate_exact_size(ui.available_size(), egui::Sense::hover());

ui.scope_builder(egui::UiBuilder::new().max_rect(rect), |ui| {
    tui(ui, ui.id().with("layout-root"))
        .reserve_available_space()
        .style(taffy::Style {
            size: percent(1.0_f32),
            flex_direction: taffy::FlexDirection::Column,
            ..Default::default()
        })
        .show(|tui| {
            // Children.
        });
});
```

Use `.with_allocated_rect(rect)` for nested layouts when the child `Ui` already
occupies the intended rectangle. If a layout moves by exactly one parent or
viewport, inspect the egui cursor origin before changing measurements.

## Container sizing

Use `.reserve_available_space()` with `size: percent(1.0)` when the current `Ui`
is the intended container. Use `.reserve_available_width()` for a content-height
section that fills only horizontally.

Avoid unconstrained `auto()` throughout a hierarchy. Decide which node owns the
available width and which node is allowed to derive height from content.

For centered stacks, center the stack as a container. Do not add offset space
above individual children to simulate centering.

## Fixed control plus flexible content

Use this for text beside a button, icon, input, or status marker:

```rust
tui.style(taffy::Style {
    flex_direction: taffy::FlexDirection::Row,
    align_items: Some(taffy::AlignItems::Center),
    gap: length(12.0_f32),
    size: taffy::Size {
        width: percent(1.0_f32),
        height: length(row_height),
    },
    ..Default::default()
})
.add(|tui| {
    tui.style(taffy::Style {
        flex_grow: 1.0,
        flex_basis: length(0.0_f32),
        min_size: taffy::Size {
            width: length(0.0_f32),
            height: length(row_height),
        },
        ..Default::default()
    })
    .ui(draw_flexible_content);

    tui.style(taffy::Style {
        size: taffy::Size {
            width: length(control_width),
            height: length(row_height),
        },
        flex_shrink: 0.0,
        ..Default::default()
    })
    .ui(draw_control);
});
```

The zero flex basis and zero minimum width are intentional. Without them, text's
intrinsic width can force controls out of place.

## Text sizing

### Wrapped text

Give a wrapped label an explicit available width in the Taffy tree:

```rust
tui.style(taffy::Style {
    size: taffy::Size {
        width: percent(1.0_f32),
        height: auto(),
    },
    ..Default::default()
})
.ui(|ui| {
    ui.add(egui::Label::new(text).wrap());
});
```

Do not leave a wrapping label as an unconstrained intrinsic leaf. It may
collapse to a one-character column during Taffy's measurement passes.

### Single-line text

Use a flexible slot with a zero minimum width and explicitly disable wrapping:

```rust
tui.style(flexible_style)
    .wrap_mode(egui::TextWrapMode::Extend)
    .ui(|ui| {
        ui.add(egui::Label::new(text).truncate());
    });
```

Use `truncate()` for variable strings such as paths and account names. Use
`Extend` without truncation for short fixed labels that must stay on one line.

When a heading is allowed to wrap, ensure its parent can gain enough height for
the additional line. Do not keep a one-line fixed-height copy block.

## Painted and interactive elements

Give a painted Taffy leaf the same fixed size as its native allocation and
prevent it from shrinking:

```rust
tui.style(taffy::Style {
    size: length(38.0_f32),
    flex_shrink: 0.0,
    ..Default::default()
})
.ui(|ui| {
    let (rect, response) = ui.allocate_exact_size(
        egui::Vec2::splat(38.0),
        egui::Sense::click(),
    );
    paint_icon(ui, rect);
    if response.clicked() {
        // Update UI state or enqueue work.
    }
});
```

The Taffy size, native hit target, and painted rectangle must agree.

Let `egui::Frame` or the painter own fill, stroke, radius, and clipping. Let a
Taffy root inside it own padding and child arrangement. Avoid compensating for
both `Frame::inner_margin` and Taffy padding unless the design contains both.

## Responsive layout

Spatula has one desktop interface with two required viewports:

- Default: `1100x720`.
- Minimum: `700x640`.

Derive compact behavior from the component's available width or assigned rect,
not global window width. This keeps nested layouts reusable.

Prefer natural flex or grid behavior first:

- Flexible content absorbs remaining width.
- Fixed controls use `flex_shrink: 0`.
- Wrapped content gets an explicit width and content-derived height.
- Grid tracks align repeated content without per-item offsets.
- `min_size` prevents a region from becoming unusable.
- `max_size` limits readable copy or oversized cards.

Add a breakpoint only when natural layout cannot preserve the intended design.
Use the smallest breakpoint-specific change needed:

- Reduce container padding or gap.
- Let a heading wrap and increase its containing block height.
- Let an aside shrink while the main region keeps a minimum width.
- Change row to column when controls cannot remain usable in one row.
- Adjust the total height of a centered stack after content gains a line.

Do not scale every dimension proportionally. Preserve typography and control hit
targets unless the design explicitly defines another size.

## Immediate-mode constraints

- Keep Taffy node IDs stable across frames and measurement passes. Use semantic
  names and stable item keys.
- Spatula configures three egui layout passes for Taffy measurement. Preserve
  that setting unless a demonstrated rendering issue requires changing it.
- Taffy callbacks can run during measurement. Keep them deterministic and free
  of external side effects.
- Act only on final egui responses such as `response.clicked()`.
- Long-running filesystem, network, authentication, and process work stays off
  the UI thread.
- Prefer one Taffy tree for one visual relationship. Do not create helpers only
  to shorten a single layout.

## Implementation workflow

1. Inspect the current component and nearby reusable styles.
2. Describe the container tree and sizing behavior before editing.
3. Keep the native shell and introduce the smallest Taffy subtree that expresses
   ordinary flow.
4. Add explicit width behavior to every wrapping or flexible text node.
5. Compile with `check-fast`.
6. Launch with the repository's `dev` command and required display variables.
7. Attach the egui inspector and use an observe, act, verify loop.
8. Inspect both required viewport sizes.
9. Run `cargo fmt -- --check`, `lint`, relevant tests, and `git diff --check`.

For UI-only verification, do not click install, repair, update, authentication,
or launch actions. Opening local dialogs and resizing is safe.

## Visual debugging

Use accessibility IDs or content locators rather than raw coordinates. Check:

- Parent bounds, padding, gap, and alignment.
- Text line count and overlap.
- Flexible rows retaining fixed controls.
- Painted backgrounds using the Taffy-assigned rectangle.
- Hit targets matching painted controls.
- Modal and screen fit at `700x640`.
- Runtime strings truncating rather than changing the layout.
- Full-parent displacement indicating an origin error.

Correct the container relationship before adding one-off pixel offsets.

## Completion criteria

- Ordinary flow has no unnecessary manual positioning.
- Rows, columns, or grids express the component's real relationships.
- Flexible and wrapped text has explicit sizing behavior.
- Default and minimum viewports have been visually inspected.
- Native interaction and operation behavior is unchanged unless requested.
- Formatting, compilation, linting, relevant tests, and diff checks pass, or a
  concrete tooling failure is reported.
