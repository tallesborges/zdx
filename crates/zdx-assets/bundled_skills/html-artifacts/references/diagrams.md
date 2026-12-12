# Diagrams

Read this before you draw a diagram: a flow, an architecture, a state machine, a before/after, or an option comparison. The user's explicit requests win over anything here (for example Mermaid, a library, or a layout they asked for).

A diagram earns its place when it shows a mechanism the reader would otherwise build from prose: where data flows, which parts talk, what changes between options, which states a request moves through. If a sentence says it faster, write the sentence.

## What to draw

- Draw the mechanism, not its name. A box named "cache" says less than the path a request takes through it and the arrow that disappears when you remove it.
- Draw only what the decision turns on. Show each boundary that matters (process, language, crate, network) as a labeled frame, and show what crosses it. Leave out parts that do not change the answer. A one-hop question can be three boxes; a migration needs every part it moves.
- To compare options or a before/after, draw each one in the same layout and mark the nodes and edges it adds, removes, or moves. One box per option, with nothing connected to the system, is a list, not a comparison.
- Label every arrow with what crosses it, using real names from the source: `writes`, `invalidates`, `polls every 30s`, `FFI call: fetchItems`. An unlabeled arrow means "related somehow".
- Use a legend only when an encoding repeats (dashed lines, status colors). Otherwise put the meaning on the mark.
- Reference diagrams (boxes, labels, containment) help the reader point at parts. Intuition diagrams (a spatial picture of the mechanism) help the reader feel how it works. A page can use both, intuition first.
- Cycles drawn as rings tend to collide with their own labels; a stepper, or a line with a return arrow, often reads better.

## One figure, one claim

- Wrap each `<svg>` in a `<figure>` with a `<figcaption>` that states what the figure shows. Explanations go in the caption, not in the drawing; labels stay short (a word or three).
- One SVG per figure, with `role="img"` and a `<title>` that carries the same claim, keeps each figure easy to caption and annotate.

## SVG mechanics

- Hand-author inline `<svg>` with native shapes (`rect`, `circle`, `line`, `path`) and `<text>`. No library and no external images, unless the user asks for one.
- Keep the SVG self-contained: no `<script>`, `<style>`, or `<foreignObject>` inside it. Markers, gradients, and `<use>` reference ids in the same SVG.
- `currentColor` on strokes, text, and arrowheads follows the page's text color in both themes. Keep a literal hue for the element that carries meaning (the option leaned toward, the hop under discussion), and check it on both backgrounds.
- Put boxes on a shared grid with equal gaps and shared baselines. Eyeballed offsets read as noise.

## Size and text on a phone

- `width="100%"` scales the whole SVG, labels included, by (rendered width / viewBox width). A 360 px phone with normal margins renders a figure about 328 px wide, so a 680-wide viewBox turns 14 px labels into about 7 px. Past artifacts often had this problem.
- Labels stay at about 11 px or more when the viewBox width is at most about 28 times the smallest label size. Other options: split a wide diagram into an overview and parts, or give it a horizontal scroll box with a minimum width. On desktop the same scaling makes labels large; cap the figure width or place figures side by side.
- For zoom, per-figure controls that change the SVG width inside its own scroll box work better than scaling the whole page.
- SVG text does not wrap. Size each box from its longest label (about 0.6 times the font size per character for sans text, more for symbols) and break lines with `tspan`. Too many boxes in one row get cramped on a phone; wrap them into rows or split the diagram.

## Connectors and contrast

- Connector paths need `fill="none"`, or they render as filled shapes. Lines that stop at box edges, and arrows routed around other boxes, read cleanly. One arrow marker with `stroke="context-stroke"` takes the color of each line that uses it.
- On a transparent SVG, the page background decides text contrast. Set the wrapper background and check contrast in both themes.
