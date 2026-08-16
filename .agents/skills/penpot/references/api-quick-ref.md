# Penpot Plugin API — quick reference (verified)

Condensed from the Penpot plugin API and checked against the live Spatula file.
All code below runs inside `tools.penpot.execute_code({ code: "..." })`.

## Shape types and creation

`penpot.createBoard()` · `createRectangle()` · `createEllipse()` ·
`createText()` · `createPath()` · `createFrame()` · `createGroup()`.
Shape type via `shape.type`: `board`, `rectangle`, `ellipse`, `text`, `path`,
`group`, `boolean`, `image`, `svg-raw`.

Set name/x/y/size/fills immediately after creation, then mutate.

## Common shape properties

| Property | Meaning | Writable |
| --- | --- | --- |
| `x`, `y` | Absolute page position | yes |
| `width`, `height` | Size (use `resize(w, h)`) | no |
| `bounds` | `{ x, y, width, height }` read-only frame | no |
| `center` | `{ x, y }` read-only center | no |
| `parentX`, `parentY` | Relative to direct parent | no |
| `boardX`, `boardY` | Relative to enclosing board | no |
| `parent`, `parentIndex`, `children` | Hierarchy | no (move via `appendChild`/`insertChild`) |
| `id`, `name`, `visible`, `hidden`, `blocked`, `opacity` | Identity/visibility | name/opacity yes |
| `borderRadius` + per-corner | Corner radius | yes |
| `constraints` | Resize constraints | yes |
| `transform`, `rotation` | Transforms | yes |

Z-order methods: `bringToFront()`, `sendToBack()`, `bringForward()`,
`sendBackward()`, `setParentIndex(i)`.

Clone/remove/export: `shape.clone()`, `shape.remove()`, `shape.export(...)`.

## Fill / Stroke / Shadow schemas

- Fill: `{ fillColor, fillOpacity }`; gradient fills use `fillColorGradient`.
- Stroke: `{ strokeColor, strokeWidth, strokeOpacity, strokeStyle }`.
- Shadow: `{ shadowColor, shadowOpacity, shadowOffsetX, shadowOffsetY,
  shadowBlur, shadowSpread }`; `shadowType: 'drop' | 'inner'`.
- Replace `fills` / `strokes` arrays wholesale (arrays are read-only):
  `shape.fills = [{ fillColor: '#D7F56D', fillOpacity: 1 }]`.

## Text

`characters`, `growType` (`'fixed' | 'auto-width' | 'auto-height'`),
`fontId`/`fontFamily`, `fontSize` (string, e.g. `"16"`), `fontWeight`,
`lineHeight`, `letterSpacing`, `align`, `verticalAlign`,
`textTransform`, `textDecoration`. Range styling via `getRange(...)` /
`applyTypography(...)`.

## Board

`clipContent`, `showInViewMode`, `children`, optional `flex` / `grid`.
`board.addFlexLayout()` or `penpotUtils.addFlexLayout(board, dir)` returns a
`FlexLayout`. `board.appendChild(shape)` / `insertChild(index, shape)`.

## FlexLayout

`dir` (`'row' | 'column'`), `wrap`, `alignItems`, `alignContent`,
`justifyItems`, `justifyContent`, `rowGap`, `columnGap`,
`topPadding`/`rightPadding`/`bottomPadding`/`leftPadding`
(or `verticalPadding`/`horizontalPadding`), `horizontalSizing` /
`verticalSizing` (`'fill' | 'auto' | 'fix'`).

Structural changes (reorder, resize, justifyContent) may leave stale child
positions; force a re-layout by toggling `flex.dir = 'row'` then `'column'`,
then re-read.

## GridLayout

`addGridLayout()`; `addRow()` / `addColumn()` / `setRow()` / `setColumn()`;
`layout.appendChild(child, row, col)` places an item at a cell.

## LayoutChildProperties

`child.layoutChild`: `absolute` (hand-position inside a layout board),
`zIndex`, `horizontalSizing` / `verticalSizing` (`'fill' | 'auto' | 'fix'`),
`alignSelf`, `topMargin`/`rightMargin`/`bottomMargin`/`leftMargin`
(or `horizontalMargin`/`verticalMargin`), `minWidth`/`maxWidth`/
`minHeight`/`maxHeight`.

## Library

`penpot.library.local` (`.colors`, `.typographies`, `.components`),
`.components.find(c => c.name === '...')`, `mainInstance()`,
`penpot.library.connected`, `penpot.library.availableLibraries`,
`penpot.library.connectLibrary(...)`. Creation: `createColor()`,
`createTypography()`, `createComponent()`.

## Penpot global

`penpot.root` (current page root), `currentFile`, `currentPage`, `selection`,
`currentUser`, `viewport`. Create helpers above plus `group()`, `ungroup()`.
Alignment: `penpot.alignHorizontal(shapes, ...)` / `penpot.alignVertical(...)`,
`distributeHorizontal()` / `distributeVertical()`. Output:
`generateStyle(sel, { type: 'css', withPrelude, includeChildren })`,
`generateMarkup(sel, { type: 'html' | 'svg' })`, `generateFontFaces()`.
Media: `uploadMediaUrl(...)` / `uploadMediaData(...)`. Pages:
`createPage()` / `openPage(...)`. Events: `penpot.on('selectionchange' | ...)`.

## penpotUtils helpers

`getPages()` · `getPageById(id)` · `getPageByName(name)` ·
`findShapeById(id)` · `findShape(pred)` · `findShapes(pred)` ·
`shapeStructure(root, depth)` (can occasionally return null — walk manually) ·
`setParentXY(shape, parentX, parentY)` · `addFlexLayout(board, dir)`.

## Coordinates — golden rule

`x`/`y` (absolute), `parentX`/`parentY` (parent-relative), `boardX`/`boardY`
(board-relative) are distinct frames. When computing margins or centering
offsets, stay in ONE frame — mixing absolute child `y` with a parent's
`parentY` produces wrong values.
