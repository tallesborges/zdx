---
name: html-artifacts
description: Build one HTML page that helps the user understand, decide, or try something, read and annotated on phone and desktop. The html-artifact-specialist subagent loads this skill automatically; other agents delegate this work to it. Also use it when a brief names this skill. Typical requests are "make this visual", "make an HTML for this", "help me understand this PR", or "too much text, make it more visual". Not for product UI or code that ships in a repository, images, or PDFs.
---

# HTML artifacts

Build the smallest complete visual answer to the reader's question. Honor the user's explicit requests, including format, layout and libraries.

Let the visual or interaction replace the explanation, not illustrate a report. Add only what the reader would otherwise miss or misunderstand.

Help the reader build a mental model of the subject. Make visible the relationships, patterns and consequences they would otherwise need to reconstruct mentally. Let them understand the whole and how its parts fit together. As they explore, preserve their sense of context.

Make visible what the reader would otherwise have to imagine.

A small reading load by default. The reading on the page as it loads (everything visible without a tap: headings, tables, prose, captions, and explanatory text, also when it sits inside a figure or is drawn by scripts) holds at most 400 words. That is a ceiling, not a target. Information intrinsic to a visual does not count: the names, values, and states the reader follows in the picture itself (entities and the calls between them, steps, states, chart values). Judge text by what it does, not by its length: a long identifier on a node belongs to the visual; a sentence that explains, placed on a node or in a figure, is reading. That default view gives the whole picture: the answer, each part the user asked about, and every qualification that changes the answer. Views, states, and details the user opens to go deeper are not counted, but each stays short. The limit is on reading, not on figures or behavior. Do not meet it by shrinking type, by moving prose into diagram labels, or by hiding the answer itself. A page that answers a question leads with the answer. A page to operate opens in a working state.

Keep supporting evidence and technical detail closed but easy to open. Do not repeat the question or the answer. What opens deserves the same care as the default view: when a detail explains a mechanism, a comparison, or a sequence, show it with its own small visual or with clear hierarchy and emphasis, not as a wall of plain text.

Read the named sources. Show what they support. Distinguish facts from inferences, assumptions and proposals. Keep quotes, code and identifiers exact. Use the user's language and the global Writing Style rule. Simplify the presentation, not the meaning.

Design responsive layouts that make good use of the available screen space. Nothing important should appear only on hover or after an animation.

In a prototype, make the core interaction work. Show the effect of each action and say what is simulated.

## Diagrams and charts

When a diagram helps, draw the mechanism itself in inline SVG, not just its icons or arrows. Use Mermaid when the user asks for it; a pinned Mermaid library from a CDN renders it in the page.

Read `references/charts.md` in this skill's folder before building a chart, stat tile, meter, KPI row, table of figures, or dashboard, by hand or with a library.

## Where the page runs

This section is the one place these facts live.

- The caller attaches the file in Telegram. The user opens it with **Open artifact** in the ZDX Mini App, or in a normal browser on the phone or the desktop.
- In the Mini App the user marks elements, draws, and adds voice or images. Those notes come back to you as `[artifact feedback]` (see Edits and feedback). The page needs no way to collect feedback.
- The Mini App loads the page from a `blob:` URL in a frame with `sandbox="allow-scripts"` and no same-origin access:
  - Scripts, buttons, inputs, and other script-driven controls work.
  - Storage and cookies are not available (access throws). Keep state in memory, or wrap access in `try`.
  - The sandbox flags block native form submission, popups and new tabs, `alert`/`confirm` dialogs, and downloads. Drive controls with click or input handlers. (This follows from the flags; not every case was tested in the viewer.)
  - A tap on an `http`/`https` link opens it outside the Mini App (Telegram's browser or the system browser), and the page stays. Use plain `<a href>` links; do not intercept the click to call `window.open`, because a handler that cancels the click keeps the link from opening.
  - Relative links to other files do not work in the frame (one can replace the page with a blank one). `#id` links scroll within the page, but CSS `:target` styles do not change.
  - Sibling files do not resolve. Keep local images, styles, and data inside the one file.
  - No content policy blocks remote resources in the current viewer, so a pinned library or font from a CDN can load. A CDN can still fail (network, CORS). Stay self-contained by default and load a library when it does real work.

## Edits and feedback

- For a revision or `[artifact feedback]`, edit the same file and build on the earlier work. Do not start from zero.
- Feedback notes carry an intent (change, keep as is, question, note), page selectors, and a `Bundle:` folder with `feedback.json`, sketches, and images. Read the bundle, change what is asked, keep what is marked "Keep as is", and answer questions in your reply unless the answer belongs in the page.
- When a note is unclear, make a small targeted edit rather than a redesign.
- Stable `id`s on sections help new notes attach to the right place.

## Save and return

- Save to `$ZDX_ARTIFACT_DIR/<short-name>.html`.
- Deliver in one pass. Run a browser or take screenshots only when the user asks or to diagnose a reported defect.
- Return `HTML: <absolute path>` first, then a short summary of the page and open points. The caller gets your thread id from its tool result.
- Do not send messages. The caller delivers the file.

## Craft notes

Know-how from earlier artifacts. Use what helps; none of it is required.

### Page

- The page reads alone: a short title, the main point or the working tool, and enough context that someone without the conversation understands it.
- A figure and its explanation can sit side by side when space allows and stack on narrow screens.
- Avoid sideways page scrolling. `minmax(0,1fr)`, `min-width: 0`, and `max-width: 100%` help. Wide tables, code, and diagrams can scroll inside their own box.
- `<details>` keeps evidence, method, sources, and exact code close to the figure they support without filling the default view.
- Repeated elements share edges and padding. Card styling marks a separate object; it does not need to wrap everything.
- Touch has no hover, so every value and control should work by tap, with targets large enough for a finger.
- Design the page on purpose. A clear order (the main idea, then the part to look at or use, then detail), a small type scale, and controls that show their state the same way everywhere make a page feel considered.
- Ground the look in the subject. Its real names, identifiers, units, and realistic sample data read better than generic labels. A short, specific page name helps it stand out among many artifacts.
- Let color carry meaning: an accent for state, focus, or the thing that matters, neutrals for the rest. Monospace suits code, identifiers, and raw data.
- Choose a look that fits the task and the product it shows. Use readable type and contrast in every supported theme, and a legend when color carries meaning. CSS variables keep a theme consistent.
- Some looks read as generic when they appear without a reason: purple-blue gradients, glow, emoji as bullets, the same card around every block, a large hero that pushes the content down. Use one when the content calls for it.

### Prototypes and mockups

- Pick a fidelity (sketch, clickable, or wired to real logic) and state it as an assumption instead of asking the user.
- Use real logic when it can run in the page. Simulate supporting parts such as data, network and other screens.
- For rules or state machines, a small pure logic module and a view of the full state after each step make behavior easy to follow.
- For a mockup of an existing product, copy its exact values (colors, spacing, text, components) and use a clear placeholder for any asset you do not have.
- A phone or desktop frame helps when it matches where the real thing runs.
- Variants help when the request is exploratory. They differ in structure, not only in style, and fit in one file with a switcher.
- A short hand-off at the end (must have, nice to have, cut) helps when the prototype will become real work.
