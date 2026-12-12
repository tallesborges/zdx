package ui

import (
	"encoding/json"
	"fmt"
	"strings"

	"charm.land/lipgloss/v2"
	"github.com/charmbracelet/x/ansi"

	"github.com/tallesborges/zdx/apps/monitor/internal/data"
	"github.com/tallesborges/zdx/apps/shared/transcript"
)

// Subtle colors of the Config tab, on top of the shared palette.
var (
	groupStyle     = lipgloss.NewStyle().Foreground(lipgloss.ANSIColor(109))
	globalStyle    = lipgloss.NewStyle().Foreground(lipgloss.ANSIColor(110))
	ancestorStyle  = lipgloss.NewStyle().Foreground(lipgloss.ANSIColor(179))
	modeStyle      = lipgloss.NewStyle().Foreground(lipgloss.ANSIColor(176))
	chipStyle      = lipgloss.NewStyle().Background(selBg).Bold(true)
	thinkingStyles = map[string]lipgloss.Style{
		"off":     dim,
		"minimal": lipgloss.NewStyle().Foreground(lipgloss.ANSIColor(108)),
		"low":     lipgloss.NewStyle().Foreground(lipgloss.ANSIColor(108)),
		"medium":  lipgloss.NewStyle().Foreground(lipgloss.ANSIColor(179)),
		"high":    lipgloss.NewStyle().Foreground(lipgloss.ANSIColor(173)),
		"xhigh":   lipgloss.NewStyle().Foreground(lipgloss.ANSIColor(167)),
		"max":     lipgloss.NewStyle().Foreground(lipgloss.ANSIColor(167)),
	}
	thinkingBars = map[string]string{"off": "·", "minimal": "▁", "low": "▂", "medium": "▄", "high": "▆", "xhigh": "▇", "max": "█"}
)

// narrowConfig is the width below which rows drop the provider.
const narrowConfig = 96

// configScope is what the tab shows and edits: the global config on its
// own, or one workspace through all its layers. Edits go to its own file.
type configScope struct {
	name     string
	root     string // empty for the global scope
	global   bool
	current  bool
	file     string
	hasFile  bool
	err      *string
	settings []data.Setting
}

// configRow is one table row: a setting, or one mode of `model_modes`.
type configRow struct {
	id      string
	setting *data.Setting
	mode    int // index into setting.Modes, or -1
}

type configTab struct {
	data   *data.Workspaces
	scopes []configScope
	index  int
	list   listState
	// view scrolls the table lines (rows and group headings).
	view listState
	edit *configEdit
	// pick is the scope picker (`/`), when open.
	pick *scopePicker
	// notice is the result of the last action, shown under the header
	// until the next key.
	notice    string
	noticeBad bool
	// saved is the id of the row the last write changed, marked until the
	// next key.
	saved string
}

func (t *configTab) set(v data.Workspaces) {
	keep, keepGlobal, had := "", false, false
	if s := t.scope(); s != nil {
		keep, keepGlobal, had = s.root, s.global, true
	}
	t.data = &v
	t.scopes = t.scopes[:0]
	if g := v.Global; g != nil {
		t.scopes = append(t.scopes, configScope{name: "global", global: true, file: g.Path, hasFile: true, err: g.Error, settings: g.Settings})
	}
	for _, w := range v.Workspaces {
		file := w.OverlayPath
		if w.OverlayIsGlobal && v.Global != nil {
			file = v.Global.Path
		}
		t.scopes = append(t.scopes, configScope{name: w.Name, root: w.Root, current: w.Current, file: file, hasFile: w.HasOverlay || w.OverlayIsGlobal, err: w.Error, settings: w.Settings})
	}
	// The tab opens on the global config; a workspace is shown only after
	// the picker selects it.
	t.index = 0
	for i, s := range t.scopes {
		if (had && s.root == keep && s.global == keepGlobal) || (!had && s.global) {
			t.index = i
			break
		}
	}
	t.list.sync(t.ids())
}

func (t *configTab) scope() *configScope {
	if t.index < len(t.scopes) {
		return &t.scopes[t.index]
	}
	return nil
}

func (t *configTab) rows() []configRow {
	s := t.scope()
	if s == nil {
		return nil
	}
	var rows []configRow
	for i := range s.settings {
		st := &s.settings[i]
		rows = append(rows, configRow{id: st.Key, setting: st, mode: -1})
		for j := range st.Modes {
			rows = append(rows, configRow{id: st.Key + "#" + st.Modes[j].Name, setting: st, mode: j})
		}
	}
	return rows
}

func (t *configTab) ids() []string {
	rows := t.rows()
	ids := make([]string, len(rows))
	for i, r := range rows {
		ids[i] = r.id
	}
	return ids
}

func (t *configTab) rowCount() int { return len(t.rows()) }

func (t *configTab) selectedRow() *configRow {
	rows := t.rows()
	if t.list.selected < len(rows) {
		return &rows[t.list.selected]
	}
	return nil
}

// showScope shows scope i from the top of its list.
func (t *configTab) showScope(i int) {
	if i != t.index {
		t.index, t.list, t.view = i, listState{}, listState{}
	}
}

// nextOverride selects the next (or previous) setting this scope's own file
// sets, wrapping around, or says why there is none.
func (t *configTab) nextOverride(forward bool) {
	s := t.scope()
	if s == nil || s.err != nil {
		return
	}
	n, known := s.setHereCount()
	switch {
	case !known:
		t.notice, t.noticeBad = "the engine service does not say which settings this file sets", true
		return
	case n == 0:
		t.notice, t.noticeBad = "nothing to jump to: "+s.relFile()+" sets no setting", true
		return
	}
	rows := t.rows()
	total := len(rows)
	for step := 1; step <= total; step++ {
		i := (t.list.selected + step) % total
		if !forward {
			i = (t.list.selected - step + 2*total) % total
		}
		if rows[i].mode < 0 {
			if here, _ := setHere(rows[i].setting); here {
				t.list.selected = i
				t.list.remember(t.ids())
				return
			}
		}
	}
}

// clearFeedback drops the last action's notice and saved mark: they last
// until the next key.
func (t *configTab) clearFeedback() { t.notice, t.noticeBad, t.saved = "", false, "" }

// setHere is whether the scope's own file sets st (Rust's `set_here`); ok
// is false when the service did not say.
func setHere(st *data.Setting) (here, ok bool) {
	if st.SetHere == nil {
		return false, false
	}
	return *st.SetHere, true
}

// setHereCount is how many settings the scope's own file sets; ok is false
// when the service does not report it.
func (s *configScope) setHereCount() (n int, ok bool) {
	for i := range s.settings {
		here, known := setHere(&s.settings[i])
		if !known {
			return 0, false
		}
		if here {
			n++
		}
	}
	return n, true
}

// overridesText counts what the scope's own file sets: a workspace's
// overrides, or how many settings the global file sets. It is "" when
// unknown.
func (s *configScope) overridesText() string {
	n, known := s.setHereCount()
	switch {
	case s.err != nil || !known:
		return ""
	case s.global:
		return dim.Render(fmt.Sprintf("%d set", n))
	case n == 0:
		return dim.Render("no overrides")
	}
	return accent.Bold(true).Render("● " + count(n, "override", "overrides"))
}

// overrides is how many settings a workspace's own file overrides; 0 for
// the global scope, a broken config, or a service that does not say.
func (s *configScope) overrides() int {
	if s.global || s.err != nil {
		return 0
	}
	n, _ := s.setHereCount()
	return n
}

// relFile is the scope's file relative to its root, or with ~ when it lies
// elsewhere (the global file).
func (s *configScope) relFile() string {
	if s.root != "" {
		if rel, ok := strings.CutPrefix(s.file, strings.TrimSuffix(s.root, "/")+"/"); ok {
			return rel
		}
	}
	return tildePath(s.file)
}

// jsonValue shows a setting value: a string bare, null as unset, anything
// else as compact JSON.
func jsonValue(raw json.RawMessage) string {
	if isNull(raw) {
		return dim.Render("(unset)")
	}
	var s string
	if json.Unmarshal(raw, &s) == nil {
		return transcript.Clean(s)
	}
	return oneLine(string(raw))
}

func isNull(raw json.RawMessage) bool { return len(raw) == 0 || string(raw) == "null" }

// stringValue is a JSON string value, or "" when it is not one.
func stringValue(raw json.RawMessage) string {
	var s string
	if isNull(raw) || json.Unmarshal(raw, &s) != nil {
		return ""
	}
	return transcript.Clean(s)
}

// specValue colors a model spec: the provider dim, the model plain, a
// thinking level by its weight, a `mode:` reference in the mode color.
func specValue(spec string) string {
	if spec == "on" {
		return ok.Render("on")
	}
	if spec == "off" {
		return dim.Render("off")
	}
	if name, isMode := strings.CutPrefix(spec, "mode:"); isMode {
		return dim.Render("mode:") + modeStyle.Render(name)
	}
	provider, rest, hasProvider := strings.Cut(spec, ":")
	if !hasProvider {
		provider, rest = "", spec
	}
	parts := strings.Split(rest, "@")
	out := ""
	if hasProvider {
		out = dim.Render(provider + ":")
	}
	out += parts[0]
	for _, mod := range parts[1:] {
		style, isLevel := thinkingStyles[strings.ToLower(mod)]
		if !isLevel {
			style = dim
		}
		out += dim.Render("@") + style.Render(mod)
	}
	return out
}

// splitLevel takes a thinking level off a spec's end: "p:m@high" is
// ("p:m", "high"). Other `@` parts (an account, `@fast`) stay.
func splitLevel(spec string) (head, level string) {
	at := strings.LastIndex(spec, "@")
	if at < 0 || at < strings.Index(spec, ":") {
		return spec, ""
	}
	if _, known := thinkingStyles[strings.ToLower(spec[at+1:])]; !known {
		return spec, ""
	}
	return spec[:at], spec[at+1:]
}

// bareSpec is a spec without its level; narrow drops the provider.
func bareSpec(spec string, narrow bool) string {
	head, _ := splitLevel(spec)
	if narrow {
		if _, model, found := strings.Cut(head, ":"); found {
			return specValue(model)
		}
	}
	return specValue(head)
}

// thinkCell is a thinking level as a bar and its name, in its color.
func thinkCell(level string) string {
	if level == "" {
		return ""
	}
	l := strings.ToLower(level)
	style, known := thinkingStyles[l]
	if !known {
		return dim.Render(level)
	}
	return style.Render(thinkingBars[l] + " " + level)
}

func settingValue(st *data.Setting) string {
	if st.Kind == "modes" && len(st.Modes) > 0 {
		return dim.Render(count(len(st.Modes), "mode", "modes"))
	}
	s := stringValue(st.Value)
	if s == "" {
		return jsonValue(st.Value)
	}
	return specValue(s)
}

// fullValue is a row's whole value: a mode reference with what it runs.
func fullValue(r *configRow) string {
	st := r.setting
	if r.mode >= 0 {
		return specValue(st.Modes[r.mode].Primary)
	}
	out := settingValue(st)
	if to := stringValue(st.ResolvesTo); to != "" {
		out += dim.Render(" → ") + specValue(to)
	}
	return out
}

// rowValue is a row's VALUE cell and THINK level.
func rowValue(r *configRow, narrow bool) (string, string) {
	st := r.setting
	if r.mode >= 0 {
		md := st.Modes[r.mode]
		_, level := splitLevel(md.Primary)
		if level == "" {
			level = md.Thinking
		}
		return bareSpec(md.Primary, narrow), level
	}
	v := stringValue(st.Value)
	switch {
	case isNull(st.Value) && len(st.Modes) == 0:
		return dim.Render("unset"), ""
	case st.Kind == "modes":
		return settingValue(st), ""
	case v == "":
		return jsonValue(st.Value), ""
	case v == "on" || v == "off":
		return specValue(v), ""
	}
	if name, isMode := strings.CutPrefix(v, "mode:"); isMode {
		head := dim.Render("mode:") + modeStyle.Render(name)
		if narrow {
			head = modeStyle.Render(name)
		}
		to := stringValue(st.ResolvesTo)
		if to == "" {
			return head + warn.Render("  no such mode here"), ""
		}
		_, level := splitLevel(to)
		return head + dim.Render(" → ") + bareSpec(to, narrow), level
	}
	_, level := splitLevel(v)
	return bareSpec(v, narrow), level
}

// fromCell is where a row's value comes from: ● this file, ○ another
// layer, · the built-in default, ✓ just written.
func fromCell(st *data.Setting, saved bool) string {
	label := sourceStyle(st.Source.Layer).Render(st.Source.Label)
	if saved {
		return ok.Bold(true).Render("✓ " + st.Source.Label)
	}
	here, known := setHere(st)
	switch {
	case !known:
		return label
	case here:
		return accent.Render("● ") + label
	case st.Source.Layer == "default":
		return dim.Render("· default")
	}
	return dim.Render("○ ") + label
}

// inheritedText is what the value falls back to without this file.
func inheritedText(st *data.Setting) string {
	if isNull(st.InheritedValue) {
		return dim.Render("unset")
	}
	if st.Kind == "modes" {
		return dim.Render("its modes")
	}
	return specValue(stringValue(st.InheritedValue))
}

func inheritedLabel(st *data.Setting) (string, string) {
	if st.InheritedSource == nil {
		return "default", "default"
	}
	return st.InheritedSource.Label, st.InheritedSource.Layer
}

func (m *Model) renderConfig(width, h int) []string {
	t := &m.config
	s := t.scope()
	if s == nil {
		out := []string{" " + bold.Render("Config")}
		if t.data != nil {
			return append(out, emptyState("No config scopes.")...)
		}
		if err := m.fetch[keyWorkspaces].err; err != nil {
			// A config that does not load names the file and the reason; keep
			// all of it.
			out = append(out, "", "  "+bad.Render("✗ Could not load workspaces:"))
			for _, l := range wrapText(oneLine(err.Error()), width-4) {
				out = append(out, "  "+l)
			}
			return out
		}
		return append(out, m.pending(keyWorkspaces, "workspaces")...)
	}
	narrow := width < narrowConfig
	out := m.configHead(width)
	out = append(out, "")
	head := len(out)

	rows := t.rows()
	var strip []string
	if len(rows) > 0 && h-head-3 >= 3 {
		strip = m.configStrip(width, rows)
	}
	room := h - head - len(strip)
	if len(rows) == 0 {
		text := "No settings."
		if s.err != nil {
			text = "No settings: this scope's config does not load. Fix the file, then r reads it again."
		}
		out = append(out, emptyState(text)...)
	} else {
		out = append(out, m.configTable(width, room, rows, narrow)...)
	}
	for len(out) < h-len(strip) {
		out = append(out, "")
	}
	out = append(out[:min(len(out), h-len(strip))], strip...)
	if t.pick != nil {
		return overlay(out, m.scopeBox(width), width, 2)
	}
	if t.edit != nil {
		return overlay(out, m.editBox(width), width, 2)
	}
	return out
}

// configHead names the one scope shown (the only scope name on screen, so
// it cannot be read as another), its path, the file an edit writes, how
// many settings that file sets, and the lines that need attention: a
// config that does not load, the last action.
func (m *Model) configHead(width int) []string {
	t := &m.config
	s := t.scope()
	right := keyStyle.Render("/") + dim.Render(" switch workspace ")
	left := " " + bold.Render("Config") + "  " + chipStyle.Render(" "+s.name+" ") + "  "
	if s.global {
		left += dim.Render("every workspace inherits it")
	} else {
		left += muted.Render(tildePath(s.root))
		if s.current {
			left += "  " + ok.Render("cwd")
		}
	}
	out := []string{leftRight(left, right, width)}

	line := dim.Render("  writes ") + s.relFile()
	if !s.hasFile {
		line += warn.Render(" (new file)")
	}
	if s.err != nil {
		line += dim.Render("  ·  ") + bad.Render("does not load")
	} else if c := s.overridesText(); c != "" {
		line += dim.Render("  ·  ") + c
		if s.overrides() > 0 {
			line += dim.Render("  ") + keyStyle.Render("n") + dim.Render(" next")
		}
	}
	out = append(out, fit(line, width))
	if s.err != nil {
		out = append(out, fit("  "+bad.Bold(true).Render("! ")+bad.Render(oneLine(*s.err)), width))
	}
	if t.notice != "" {
		mark, style := "✓ ", ok
		if t.noticeBad {
			mark, style = "! ", bad
		}
		out = append(out, fit("  "+style.Bold(true).Render(mark)+style.Render(oneLine(t.notice)), width))
	}
	return out
}

// configTable lays out the rows under group headings in h lines (header
// included), keeping the selection visible.
func (m *Model) configTable(width, h int, rows []configRow, narrow bool) []string {
	t := &m.config
	setW, thinkW, fromW := 28, 9, 13
	switch {
	case width < 72:
		setW, thinkW, fromW = 20, 8, 10
	case narrow:
		setW, thinkW, fromW = 26, 8, 11
	}
	tb := table{cols: []col{
		{title: "SETTING", max: setW},
		{title: "VALUE", flex: true, min: 12},
		{title: "THINK", max: thinkW},
		{title: "FROM", max: fromW},
		{title: "NOTE", max: 44, minWidth: 140},
	}}
	// lines are the table lines: a group heading, or the row it shows.
	type line struct {
		heading string
		row     int
	}
	var lines []line
	sel, group := 0, "\x00"
	for i := range rows {
		r := &rows[i]
		st := r.setting
		if r.mode < 0 && st.Group != group {
			group = st.Group
			lines = append(lines, line{heading: group, row: -1})
		}
		if i == t.list.selected {
			sel = len(lines)
		}
		lines = append(lines, line{row: len(tb.rows)})
		value, level := rowValue(r, narrow)
		saved := t.saved == r.id
		var label, from, note string
		if r.mode >= 0 {
			md := st.Modes[r.mode]
			branch := "├ "
			if r.mode == len(st.Modes)-1 {
				branch = "└ "
			}
			label = "    " + ruleStyle.Render(branch) + modeStyle.Render(md.Name)
			note = dim.Render(md.Description)
			if saved {
				from = ok.Bold(true).Render("✓ saved")
			}
		} else {
			here, _ := setHere(st)
			label = "  " + st.Label
			switch {
			case here && !t.scope().global:
				label = accent.Bold(true).Render("● ") + bold.Render(st.Label)
			case here:
				label = "  " + bold.Render(st.Label)
			case st.Source.Layer == "default":
				label = "  " + dim.Render(st.Label)
			}
			from = fromCell(st, saved)
			if il, _ := inheritedLabel(st); here && il != st.Source.Label {
				note = dim.Render("over ") + inheritedText(st) + dim.Render(" · "+il)
			}
		}
		tb.rows = append(tb.rows, []cell{c(label), c(value), c(thinkCell(level)), c(from), c(note)})
	}
	tb.layout(width)
	out := []string{tb.header()}
	view := listState{selected: sel, offset: t.view.offset}
	start, end := view.window(len(lines), max(h-1, 1))
	t.view.offset = view.offset
	t.list.page = view.page
	for _, l := range lines[start:end] {
		if l.row < 0 {
			out = append(out, "  "+groupStyle.Render(l.heading))
			continue
		}
		out = append(out, tb.row(l.row, l.row == t.list.selected, width))
	}
	return out
}

// configStrip says what the selected row hides: where its value is set,
// what it overrides, and what ↵ and x do there.
func (m *Model) configStrip(width int, rows []configRow) []string {
	t := &m.config
	s := t.scope()
	narrow := width < narrowConfig
	legend := accent.Render("●") + dim.Render(" set here  ") + dim.Render("○ inherited  · default")
	if narrow {
		legend = accent.Render("●") + dim.Render(" here ") + dim.Render("○ inherited")
	}
	r := t.selectedRow()
	if r == nil || len(rows) == 0 {
		return []string{ruleLR("", legend, width), "", ""}
	}
	st := r.setting
	here, known := setHere(st)
	var title string
	if r.mode >= 0 {
		title = dim.Render("mode ") + modeStyle.Bold(true).Render(st.Modes[r.mode].Name)
	} else {
		title = bold.Render(st.Label)
		if st.Key != st.Label && !narrow {
			title += dim.Render("  " + st.Key)
		}
	}
	if narrow {
		v := stringValue(st.ResolvesTo)
		if r.mode >= 0 {
			v = st.Modes[r.mode].Primary
		} else if v == "" {
			v = stringValue(st.Value)
		}
		if strings.Contains(v, ":") && !strings.HasPrefix(v, "mode:") {
			title += " " + specValue(v)
		}
	}

	var what string
	il, ilayer := inheritedLabel(st)
	switch {
	case r.mode >= 0:
		md := st.Modes[r.mode]
		what = md.Description
		if len(md.Alternatives) > 0 {
			alts := make([]string, len(md.Alternatives))
			for i, a := range md.Alternatives {
				alts[i] = specValue(a)
			}
			what += dim.Render("  ·  or ") + strings.Join(alts, dim.Render(", "))
		}
	case !known:
		what = dim.Render("from ") + sourceStyle(st.Source.Layer).Render(st.Source.Label) + sourcePath(st.Source)
	case here && il != st.Source.Label && !isNull(st.InheritedValue):
		what = accent.Render("● set here") + dim.Render("  ·  overrides ") + inheritedText(st) + dim.Render(" from ") + sourceStyle(ilayer).Render(il)
	case here:
		what = accent.Render("● set here") + dim.Render("  ·  nothing under it")
	case st.Source.Layer == "default":
		what = dim.Render("· built-in default, no config file sets it")
	default:
		what = dim.Render("○ from ") + sourceStyle(st.Source.Layer).Render(st.Source.Label) + sourcePath(st.Source)
	}

	enter := accent.Bold(true).Render("↵") + " " + configAction(r, s)
	k := func(key, what string) string { return accent.Bold(true).Render(key) + dim.Render(" "+what) }
	switch {
	case r.mode >= 0:
		enter = k("↵", "primary") + "  " + k("e", "description") + "  " + k("l", "alternatives") + "  " + k("d", "delete") + "  " + k("a", "add")
	case st.Kind == "modes":
		enter = k("a", "add a mode") + dim.Render("  ·  ↵ e l d on a mode row")
	}
	var reset string
	switch {
	case known && !here:
		reset = ruleStyle.Render("x  nothing to reset in this file")
	case r.mode >= 0 || st.Kind == "modes":
		reset = accent.Bold(true).Render("x") + dim.Render(" reset all modes in this file")
	case !known:
		reset = accent.Bold(true).Render("x") + dim.Render(" reset removes it from this file")
	default:
		reset = accent.Bold(true).Render("x") + dim.Render(" reset → ") + inheritedText(st) + dim.Render(" ("+il+")")
	}
	return []string{ruleLR(title, legend, width), fit("  "+what, width), fit("  "+enter+"     "+reset, width)}
}

func sourcePath(src data.SettingSource) string {
	if src.Path == nil {
		return ""
	}
	return dim.Render("  " + tildePath(*src.Path))
}

// configAction is what ↵ does on a row.
func configAction(r *configRow, s *configScope) string {
	st := r.setting
	switch {
	case r.mode >= 0:
		return "pick the model for mode " + st.Modes[r.mode].Name
	case st.Kind == "toggle":
		if stringValue(st.Value) == "on" {
			return "turn it off"
		}
		return "turn it on"
	case st.Kind == "transcription" || st.Kind == "speech":
		return "type a model id"
	}
	if here, known := setHere(st); here || !known {
		return "pick a model or mode"
	}
	if !s.hasFile {
		return "set it here (creates the file)"
	}
	return "set it in this file"
}

// ruleLR is a rule with a label on the left and one on the right.
func ruleLR(left, right string, width int) string {
	head := ruleStyle.Render("── ")
	if left != "" {
		head += left + " "
	}
	tail := ""
	if right != "" {
		tail = " " + right + ruleStyle.Render(" ──")
	}
	n := width - ansi.StringWidth(head) - ansi.StringWidth(tail)
	if n < 1 {
		tail, n = "", max(width-ansi.StringWidth(head), 0)
	}
	return fit(head+ruleStyle.Render(strings.Repeat("─", n))+tail, width)
}

// leftRight puts right at the end of a width-wide line after left.
func leftRight(left, right string, width int) string {
	gap := width - ansi.StringWidth(left) - ansi.StringWidth(right)
	if gap < 1 {
		return fit(left, width)
	}
	return left + strings.Repeat(" ", gap) + right
}

// box draws lines in a rounded frame bw cells wide.
func box(title string, lines []string, bw int) []string {
	iw := bw - 4
	head := ruleStyle.Render("╭─ ") + title + " "
	out := []string{head + ruleStyle.Render(strings.Repeat("─", max(bw-ansi.StringWidth(head)-1, 0))+"╮")}
	for _, l := range lines {
		out = append(out, ruleStyle.Render("│ ")+pad(fit(l, iw), iw)+ruleStyle.Render(" │"))
	}
	return append(out, ruleStyle.Render("╰"+strings.Repeat("─", bw-2)+"╯"))
}

// overlay draws box lines over base from line y, centered, with the base
// dimmed so the box reads as the one active part. Lines past the base are
// dropped.
func overlay(base, boxLines []string, width, y int) []string {
	out := make([]string, len(base))
	for i, l := range base {
		out[i] = dim.Render(pad(ansi.Strip(l), width))
	}
	if len(boxLines) == 0 {
		return out
	}
	bw := ansi.StringWidth(boxLines[0])
	x := max((width-bw)/2, 0)
	for i, bl := range boxLines {
		j := y + i
		if j >= len(out) {
			break
		}
		plain := pad(ansi.Strip(base[j]), width)
		out[j] = fit(dim.Render(ansi.Truncate(plain, x, ""))+bl+dim.Render(ansi.TruncateLeft(plain, x+bw, "")), width)
	}
	return out
}

// listLines are up to h entries of a box list around the selection, the
// selected one marked and on the selection background.
func listLines(lefts, rights []string, l *listState, h, iw int) []string {
	start, end := l.window(len(lefts), h)
	var out []string
	for i := start; i < end; i++ {
		text := "  " + lefts[i]
		gap := iw - ansi.StringWidth(text) - ansi.StringWidth(rights[i])
		line := text + strings.Repeat(" ", max(gap, 1)) + rights[i]
		if i == l.selected {
			line = accent.Background(selBg).Render("▌ ") + lipgloss.NewStyle().Background(selBg).Render(pad(fit(ansi.Strip(lefts[i])+strings.Repeat(" ", max(gap, 1))+ansi.Strip(rights[i]), iw-2), iw-2))
		}
		out = append(out, fit(line, iw))
	}
	return out
}

func sourceStyle(layer string) lipgloss.Style {
	switch layer {
	case "default":
		return dim
	case "global":
		return globalStyle
	case "ancestor":
		return ancestorStyle
	}
	return accent
}
