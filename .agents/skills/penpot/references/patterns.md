# Penpot layout patterns (reusable)

Recipes distilled from the Spatula onboarding work and the upstream
penpot-design reference. All code runs inside `tools.penpot.execute_code`.

## Centered column stack

The pattern used for the onboarding right-column stacks: a transparent flex
board that centers its children both axes, so content stays centered when the
region resizes.

```js
const container = penpot.createBoard();
container.name = 'Content layout';
container.fills = [];
container.x = 340;          // absolute page coords
container.y = 148;
container.resize(760, 652);
const flex = penpotUtils.addFlexLayout(container, 'column'); // preserves child order
flex.justifyContent = 'center';  // vertical centering
flex.alignItems = 'start';       // horizontal: left-align; add left/right padding
flex.leftPadding = 84;
flex.rightPadding = 84;
board.appendChild(container);

for (const child of piecesInVisualOrder) {
  container.appendChild(child);
  child.layoutChild.topMargin = gapAbove(child);   // 0 for first
  child.layoutChild.horizontalSizing = child.width > 200 ? 'fill' : 'fix';
  child.layoutChild.verticalSizing = 'fix';
}
```

Notes:
- Append children in visual order; `penpotUtils.addFlexLayout` keeps that order.
- For a symmetric horizontal margin, pad both sides and use `fill` sizing on
  wide children; a narrow `fix` child left-aligns under `alignItems: 'start'`.
- After any structural change, force a re-layout (toggle `flex.dir`) and re-read.

## Centered row (button bar)

```js
const bar = penpot.createBoard();
bar.name = 'Actions';
bar.fills = [];
bar.resize(592, 50);
const f = penpotUtils.addFlexLayout(bar, 'row');
f.justifyContent = 'space-between'; // or 'center'
f.alignItems = 'center';
container.appendChild(bar);
```

## Card

```js
const card = penpot.createBoard();
card.name = 'Card';
card.fills = [{ fillColor: '#1F2424', fillOpacity: 1 }];
card.borderRadius = 18;
card.resize(592, 190);
const f = penpotUtils.addFlexLayout(card, 'column');
f.topPadding = 24; f.bottomPadding = 24; f.leftPadding = 24; f.rightPadding = 24;
f.rowGap = 22;
```

## Grid

```js
const grid = penpot.createBoard();
grid.name = 'Grid';
grid.resize(592, 78);
const g = grid.addGridLayout();
g.addColumn('flex', 1);
g.addColumn('flex', 1);
g.addColumn('flex', 1);
grid.appendChild(item1, 0, 0);
grid.appendChild(item2, 0, 1);
grid.appendChild(item3, 0, 2);
```

## Centering verification

Compute margins in one frame only (prefer `parentY` relative to a shared
board). A stack is centered when `topMargin === bottomMargin` and
`leftPadding === rightPadding`. Use `shape.bounds`/`shape.center` to avoid
float-noise rounding.
