# Charts

Read this before you build a chart, stat tile, meter, KPI row, table of figures, or dashboard, by hand or with a library. The user's explicit requests win over anything here (for example a chart type or a library they asked for).

## Form before color

Pick the form from what the reader must do with the data. A chart earns its place when the shape of the data matters; sometimes the right form is not a chart.

| The data is | Use | Not |
|---|---|---|
| One current value (maybe a trend) | Stat tile: value, change, small trend line | A one-bar chart |
| A few headline numbers | A row of stat tiles | A grouped bar chart |
| A few exact values | A table | A chart |
| One ratio against a limit | Meter | A two-slice pie |
| One whole in 6 parts or fewer, read at a glance | Segmented bar | Donut or pie |
| Parts to compare or rank | Ranked horizontal bars, largest first (keep a natural order, such as age bands) | Donut or pie |
| More than about 7 classes that all matter | A table, or a table plus a chart | More colors |
| Trend over time | Line (area for one series) | |
| Before and after per item | Dumbbell (two dots joined by a line) | Two bar charts |
| One series is the point, the rest is context | Emphasis: accent on that series, the rest gray | A color per series |

## Data

- Compute every plotted value from the source rows. Do not estimate, and do not invent missing points; show a gap as a gap.
- Draw to scale, start bars at zero, and show units.
- One y-axis per chart; two axes on one chart invite false comparisons. To compare series with different scales, use two charts or index both to 100 at the start.
- Round displayed numbers to what the reader needs.

## Color

- Sequential data: one hue from light to dark. Diverging data: two opposite hues (one warm, one cool) with a neutral gray middle.
- Use categorical colors only when the series are the subject. With 1 to 3 series, label them directly. With 4 to 6, labels or a legend are required. Past 7 or 8, fold the tail into "Other" or split into small multiples. Do not add hues to fix too many series.
- Do not color bars darker where they are bigger when the categories have no order (teams, products); one series gets one color.
- A color stays with its entity when a filter or view changes.
- Status colors (good, bad) only for status, not for identity.

## Marks and labels

The data is the only loud part.

- Bars at most about 24 px thick, lines about 2 px, dots at least 8 px. Gridlines and axes are solid 1 px lines in a light gray, never dashed.
- Separate touching marks with a 2 px gap in the background color, not a border.
- Two or more series always get a legend; one series needs none (the title says what it shows).
- Label sparingly: the end, the extreme, or the series the story is about. Never a number on every point. A bar's end label is one number.
- Put a label inside a bar only when it fits with padding; otherwise put it outside the bar end. Never clip text.
- Big numbers use the page's sans font. Use `tabular-nums` only where numbers line up in columns.
- Size a chart box to include its axis labels, so it does not get its own small scroll.

## Values without hover

- Every value is readable by tap or in a table. Tooltips can add detail, but they never hold the only copy. A table view in `<details>` next to the chart works well.
- Tap targets are at least about 24 px, also for small dots.

## Tools

- Hand-written SVG suits small charts. A charting library helps when it saves real work (many points, interaction). The phone sizing notes in this skill's `references/diagrams.md` apply to hand-written charts too.
