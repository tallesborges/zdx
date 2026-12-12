package ui

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"strings"

	tea "charm.land/bubbletea/v2"
	"github.com/charmbracelet/x/ansi"

	"github.com/tallesborges/zdx/apps/monitor/internal/data"
	"github.com/tallesborges/zdx/apps/monitor/internal/source"
)

// ConfigWriter is what config edits need from the backend. Rust checks and
// writes every change; the monitor only picks the value.
type ConfigWriter interface {
	Picker(ctx context.Context, root string) (data.Picker, error)
	ChangeSetting(ctx context.Context, ch source.SettingChange) (data.ChangeOutcome, error)
}

type editStage int

const (
	stagePick editStage = iota
	stageLevel
	stageText
	stageConfirm
	// Mode list edits (config_modes.go).
	stageName
	stageDescription
	stageAlternatives
)

// configEdit is one edit in progress: pick a value, then confirm what Rust
// reports the write would change.
type configEdit struct {
	stage editStage
	gen   uint64
	scope configScope
	key   string
	label string
	// row is the edited row's id, setting the setting as the tab showed it.
	row     string
	setting data.Setting
	reset   bool
	// mode is the index of the edited mode in modes, or -1. setting.Modes
	// keeps the list as the tab showed it; modes is the edited copy.
	mode  int
	modes []data.ModeView
	// op is what a mode edit changes (opNone for any other setting).
	op modeOp
	// alt is the alternative a pick replaces (len for a new one); alts is
	// the alternatives list's selection.
	alt  int
	alts listState

	picker   *data.Picker
	loadErr  error
	filter   string
	list     listState
	levelsOf *data.PickerModel

	text string

	// value is the new value, nil for a reset; shown is its display.
	value    *string
	shown    string
	outcome  *data.ChangeOutcome
	checkErr error
	applying bool

	// cancelRead stops the running read (picker or dry run) when the edit
	// closes, so a `zdx` child stalled on an unreadable config does not
	// outlive it. A write is never cancelled here.
	cancelRead context.CancelFunc
}

// readContext is the budget of the edit's next read; it cancels the one
// before.
func (e *configEdit) readContext(parent context.Context) (context.Context, context.CancelFunc) {
	e.stopRead()
	ctx, cancel := context.WithTimeout(parent, source.CLITimeout)
	e.cancelRead = cancel
	return ctx, cancel
}

func (e *configEdit) stopRead() {
	if e.cancelRead != nil {
		e.cancelRead()
		e.cancelRead = nil
	}
}

// closeConfigEdit ends the open edit and its running read.
func (m *Model) closeConfigEdit() {
	if e := m.config.edit; e != nil {
		e.stopRead()
	}
	m.config.edit = nil
}

type configPickerMsg struct {
	gen    uint64
	picker data.Picker
	err    error
}

type configChangeMsg struct {
	gen     uint64
	dryRun  bool
	outcome data.ChangeOutcome
	err     error
}

// pickEntry is one line of the value picker.
type pickEntry struct {
	label, detail, value string
	model                *data.PickerModel
}

func (m *Model) configWriter() ConfigWriter {
	w, _ := m.backend.(ConfigWriter)
	return w
}

// startConfigEdit opens the edit of the selected row, or resets it.
func (m *Model) startConfigEdit(reset bool) tea.Cmd {
	t := &m.config
	r, s := t.selectedRow(), t.scope()
	if r == nil || s == nil {
		return nil
	}
	if m.configWriter() == nil {
		t.notice, t.noticeBad = "this backend cannot write config", true
		return nil
	}
	st := r.setting
	if here, known := setHere(st); reset && known && !here {
		t.notice, t.noticeBad = "nothing to reset: this file does not set "+st.Label, true
		return nil
	}
	m.configGen++
	e := &configEdit{gen: m.configGen, scope: *s, key: st.Key, label: st.Label, row: r.id, setting: *st, reset: reset, mode: r.mode, modes: cloneModes(st.Modes)}
	t.edit = e
	if reset {
		e.shown = "reset (remove it from this file)"
		if st.Kind == "modes" {
			e.shown = "reset (remove every mode from this file)"
		}
		return m.checkChange(nil)
	}
	switch {
	case r.mode >= 0:
		e.label = "mode " + st.Modes[r.mode].Name + " primary"
		e.op = opPrimary
		return m.loadPicker()
	case st.Kind == "modes":
		m.closeConfigEdit()
		t.notice, t.noticeBad = "pick a mode row to change its model, or a to add a mode", true
		return nil
	case st.Kind == "toggle":
		var cur string
		_ = json.Unmarshal(st.Value, &cur)
		next := "on"
		if cur == "on" {
			next = "off"
		}
		e.shown = next
		return m.checkChange(&next)
	case st.Kind == "transcription" || st.Kind == "speech":
		e.stage = stageText
		var cur string
		_ = json.Unmarshal(st.Value, &cur)
		e.text = cur
		return nil
	}
	return m.loadPicker()
}

func (m *Model) loadPicker() tea.Cmd {
	e, w := m.config.edit, m.configWriter()
	e.stage = stagePick
	root := e.scope.root
	if root == "" {
		root = m.opts.Root
	}
	ctx, cancel := e.readContext(m.ctx)
	gen := e.gen
	return func() tea.Msg {
		defer cancel()
		p, err := w.Picker(ctx, root)
		return configPickerMsg{gen: gen, picker: p, err: err}
	}
}

func (m *Model) checkChange(value *string) tea.Cmd {
	return m.change(value, true)
}

func (m *Model) change(value *string, dryRun bool) tea.Cmd {
	e, w := m.config.edit, m.configWriter()
	e.stage, e.value = stageConfirm, value
	if dryRun {
		e.outcome, e.checkErr = nil, nil
	} else {
		e.applying = true
	}
	ch := source.SettingChange{Key: e.key, Value: value, Workspace: e.scope.root, DryRun: dryRun}
	var ctx context.Context
	var cancel context.CancelFunc
	if dryRun {
		ctx, cancel = e.readContext(m.ctx)
	} else {
		e.stopRead()
		ctx, cancel = context.WithTimeout(m.ctx, source.CLITimeout)
	}
	gen := e.gen
	return func() tea.Msg {
		defer cancel()
		out, err := w.ChangeSetting(ctx, ch)
		return configChangeMsg{gen: gen, dryRun: dryRun, outcome: out, err: err}
	}
}

func (m *Model) applyConfigPicker(msg configPickerMsg) {
	e := m.config.edit
	if e == nil || e.gen != msg.gen {
		return
	}
	if msg.err == nil && msg.picker.ConfigError != nil {
		msg.err = errors.New(*msg.picker.ConfigError)
	}
	e.picker, e.loadErr = &msg.picker, msg.err
}

func (m *Model) applyConfigChange(msg configChangeMsg) tea.Cmd {
	t := &m.config
	e := t.edit
	if e == nil || e.gen != msg.gen {
		return nil
	}
	if msg.dryRun {
		e.outcome, e.checkErr = &msg.outcome, msg.err
		return nil
	}
	e.applying = false
	if msg.err != nil {
		e.checkErr = msg.err
		return nil
	}
	t.edit = nil
	verb := "wrote"
	switch {
	case !msg.outcome.Changed:
		verb = "no change to"
	case e.reset:
		verb = "reset"
	}
	file := e.scope
	file.file = msg.outcome.File
	what := verb + " " + e.key
	if done := e.modeDone(); done != "" && msg.outcome.Changed {
		what = done
	}
	t.notice, t.noticeBad = fmt.Sprintf("%s in %s", what, file.relFile()), false
	if msg.outcome.Changed {
		t.saved = e.row
		t.list.id = e.row
	}
	m.invalidate(keyWorkspaces)
	return m.refresh(m.now())
}

// entries are the picker lines that match the filter.
func (e *configEdit) entries() []pickEntry {
	var out []pickEntry
	if e.stage == stageLevel && e.levelsOf != nil {
		md := e.levelsOf
		for _, name := range []string{"off", "minimal", "low", "medium", "high", "xhigh", "max"} {
			if spec, ok := md.Specs[name]; ok {
				out = append(out, pickEntry{label: name, detail: spec, value: spec})
			}
		}
		return out
	}
	if e.picker == nil {
		return nil
	}
	f := strings.ToLower(e.filter)
	match := func(s string) bool { return f == "" || strings.Contains(strings.ToLower(s), f) }
	if e.mode < 0 {
		for _, md := range e.picker.Modes {
			if match(md.Ref) {
				out = append(out, pickEntry{label: md.Ref, detail: "model mode", value: md.Ref})
			}
		}
	}
	for i := range e.picker.Models {
		md := &e.picker.Models[i]
		if !match(md.ID) {
			continue
		}
		detail := "no levels"
		if len(md.Specs) > 0 {
			detail = count(len(md.Specs), "level", "levels") + " ›"
		}
		out = append(out, pickEntry{label: md.ID, detail: detail, value: md.ID, model: md})
	}
	return out
}

// picked turns a chosen spec into the value to write: the spec itself, or
// for a mode edit the whole mode list with that spec in place.
func (m *Model) picked(spec string) tea.Cmd {
	e := m.config.edit
	if e.op == opNone {
		e.shown = spec
		return m.checkChange(&spec)
	}
	return m.pickedForMode(spec)
}

// configEditKey handles every key while an edit is open.
func (m *Model) configEditKey(msg tea.KeyPressMsg) tea.Cmd {
	t := &m.config
	e := t.edit
	key := msg.String()
	if key == "esc" {
		switch {
		case e.stage == stageLevel:
			e.stage, e.list = stagePick, listState{}
		case e.op == opAlternatives && (e.stage == stagePick || (e.stage == stageConfirm && !e.applying)):
			// Back to the list with its edits kept.
			e.stopRead()
			e.stage, e.filter, e.list = stageAlternatives, "", listState{}
			e.outcome, e.checkErr = nil, nil
		default:
			m.closeConfigEdit()
		}
		return nil
	}
	switch e.stage {
	case stageName, stageDescription, stageAlternatives:
		return m.modeEditKey(msg)
	case stagePick, stageLevel:
		entries := e.entries()
		switch key {
		case "enter":
			if e.list.selected >= len(entries) {
				return nil
			}
			en := entries[e.list.selected]
			if e.stage == stagePick && en.model != nil && len(en.model.Specs) > 0 {
				e.stage, e.levelsOf, e.list = stageLevel, en.model, listState{}
				return nil
			}
			return m.picked(en.value)
		case "up", "down", "pgup", "pgdown", "home", "end", "ctrl+u", "ctrl+d":
			e.list.key(key, len(entries), e.list.pageSize())
		case "backspace":
			if e.stage == stagePick && e.filter != "" {
				e.filter = e.filter[:len(e.filter)-1]
				e.list = listState{}
			}
		default:
			if e.stage == stagePick && len(msg.Text) > 0 {
				e.filter += msg.Text
				e.list = listState{}
			}
		}
	case stageText:
		switch key {
		case "enter":
			v := strings.TrimSpace(e.text)
			if v == "" {
				return nil
			}
			e.shown = v
			return m.checkChange(&v)
		case "backspace":
			if e.text != "" {
				r := []rune(e.text)
				e.text = string(r[:len(r)-1])
			}
		default:
			if len(msg.Text) > 0 {
				e.text += msg.Text
			}
		}
	case stageConfirm:
		if key == "enter" && !e.applying && e.checkErr == nil && e.outcome != nil {
			return m.change(e.value, false)
		}
	}
	return nil
}

// editBox is the open edit: the value picker, the thinking level, a typed
// model id, or the dry run's before, after, and reach, then the write.
func (m *Model) editBox(width int) []string {
	e := m.config.edit
	bw := min(width-6, 80)
	iw := bw - 4
	narrow := width < narrowConfig
	st := &e.setting
	row := &configRow{id: e.row, setting: st, mode: e.mode}
	title := bold.Render("Edit ")
	if e.reset {
		title = bold.Render("Reset ")
	}
	switch {
	case e.reset && st.Kind == "modes":
		title += bold.Render("every mode")
	case e.op != opNone && e.op != opPrimary:
		title = e.modeTitle()
	case e.mode >= 0:
		title += bold.Render("mode ") + modeStyle.Bold(true).Render(e.target().Name)
	default:
		title += bold.Render(st.Label)
	}
	scope := accent.Render(e.scope.name)
	if e.scope.global {
		scope = globalStyle.Render("global")
	}
	title += dim.Render("  in ") + scope
	current := stringValue(st.Value)
	if e.mode >= 0 {
		current = e.target().Primary
	}
	if e.op == opAlternatives {
		current = ""
		if alts := e.modes[e.mode].Alternatives; e.alt < len(alts) {
			current = alts[e.alt]
		}
	}
	nowMark := ok.Render("● now")
	var lines []string
	switch e.stage {
	case stageName, stageDescription, stageAlternatives:
		lines = m.modeEditLines(iw)
	case stagePick, stageLevel:
		lines = append(lines, dim.Render("now   ")+e.nowValue(row))
		if e.stage == stageLevel {
			lines = append(lines, dim.Render("model ")+specValue(e.levelsOf.ID)+dim.Render("  ·  thinking level"))
		} else {
			hint := "   model or mode"
			if e.mode >= 0 {
				hint = "   model"
			}
			if narrow {
				hint = ""
			}
			lines = append(lines, dim.Render("find  ")+accent.Render("/"+e.filter+"▏")+dim.Render(hint))
		}
		lines = append(lines, ruleStyle.Render(strings.Repeat("─", iw)))
		switch {
		case e.loadErr != nil:
			lines = append(lines, bad.Render(oneLine(e.loadErr.Error())))
		case e.picker == nil:
			lines = append(lines, dim.Render("loading models…"))
		default:
			lines = append(lines, m.pickLines(iw, current, nowMark, narrow)...)
		}
		choose, back := " choose", " cancel"
		if e.op == opAlternatives {
			back = " back"
		}
		if e.stage == stageLevel {
			choose, back = " check", " back"
		}
		lines = append(lines, "", keyStyle.Render("↑↓")+dim.Render(" move  ")+keyStyle.Render("↵")+dim.Render(choose)+keyStyle.Render("  esc")+dim.Render(back))
	case stageText:
		lines = append(lines, dim.Render("now       ")+fullValue(row), "",
			dim.Render("model id  ")+accent.Render(e.text+"▏"), "",
			keyStyle.Render("↵")+dim.Render(" check  ")+keyStyle.Render("esc")+dim.Render(" cancel"))
	default:
		lines = append(lines, m.confirmLines(iw, row, narrow)...)
	}
	return box(title, lines, bw)
}

// pickLines are the picker entries: each mode with what it runs in this
// scope, each model with its levels, and ● on the current value.
func (m *Model) pickLines(iw int, current, nowMark string, narrow bool) []string {
	e := m.config.edit
	entries := e.entries()
	if len(entries) == 0 {
		return []string{dim.Render("nothing matches")}
	}
	modeW, modelW := 0, 0
	for _, en := range entries {
		if strings.HasPrefix(en.value, "mode:") && en.model == nil {
			modeW = max(modeW, ansi.StringWidth(en.label)+2)
		} else {
			modelW = max(modelW, ansi.StringWidth(en.label)+2)
		}
	}
	modelW = min(modelW, max(iw-24, 12))
	lefts, rights := make([]string, len(entries)), make([]string, len(entries))
	for i, en := range entries {
		isNow := current != "" && current == en.value
		switch {
		case e.stage == stageLevel:
			lefts[i] = pad(thinkCell(en.label), 10) + dim.Render(en.detail)
		case en.model == nil && strings.HasPrefix(en.value, "mode:"):
			target := dim.Render("mode")
			if md := e.scopeMode(strings.TrimPrefix(en.value, "mode:")); md != nil {
				_, level := splitLevel(md.Primary)
				if level == "" {
					level = md.Thinking
				}
				target = dim.Render("→ ") + bareSpec(md.Primary, narrow) + "  " + thinkCell(level)
			}
			lefts[i] = pad(specValue(en.label), modeW) + target
		default:
			isNow = current != "" && (current == en.value || strings.HasPrefix(current, en.value+"@"))
			lefts[i] = pad(fit(specValue(en.label), modelW), modelW) + dim.Render(en.detail)
		}
		if isNow {
			rights[i] = nowMark
		}
	}
	return listLines(lefts, rights, &e.list, 9, iw)
}

// scopeMode is the scope's mode called name, as its `model_modes` shows.
func (e *configEdit) scopeMode(name string) *data.ModeView {
	for i := range e.scope.settings {
		st := &e.scope.settings[i]
		if st.Kind != "modes" {
			continue
		}
		for j := range st.Modes {
			if st.Modes[j].Name == name {
				return &st.Modes[j]
			}
		}
	}
	return nil
}

// confirmLines are the dry run: the file, the value before and after, which
// workspaces read the file's value, and what ↵ writes.
func (m *Model) confirmLines(iw int, row *configRow, narrow bool) []string {
	e := m.config.edit
	st := row.setting
	key := st.Key
	if e.mode >= 0 && !e.reset {
		key = "model_modes · " + e.target().Name + " " + e.op.part()
	}
	file := dim.Render(e.scope.relFile())
	if !e.scope.hasFile {
		file += warn.Render(" new file")
	}
	lines := []string{leftRight(muted.Render(key), file, iw), ""}
	if e.op != opNone && e.op != opPrimary {
		lines = append(lines, e.modeDiffLines(iw)...)
		return append(lines, m.checkLines(iw, narrow)...)
	}

	before := fullValue(row)
	switch {
	case e.reset && st.Kind == "modes":
		before = settingValue(st)
	case isNull(st.Value) && e.mode < 0:
		before = dim.Render("unset")
	}
	src := st.Source.Label
	switch here, known := setHere(st); {
	case known && here:
		lines = append(lines, bad.Bold(true).Render("- ")+before)
	case known:
		if e.mode < 0 && !isNull(st.Value) {
			before = settingValue(st)
		}
		lines = append(lines, ruleStyle.Render("- ")+dim.Render("not set here · uses ")+before+dim.Render(" from "+src))
	default:
		lines = append(lines, ruleStyle.Render("- ")+before+dim.Render(" from "+src))
	}
	il, _ := inheritedLabel(st)
	switch {
	case e.reset && (e.mode >= 0 || st.Kind == "modes"):
		lines = append(lines, ok.Bold(true).Render("+ ")+dim.Render("removed · the modes from "+il+" apply"))
	case e.reset:
		lines = append(lines, ok.Bold(true).Render("+ ")+dim.Render("removed · falls back to ")+inheritedText(st)+dim.Render(" from "+il))
	default:
		lines = append(lines, ok.Bold(true).Render("+ ")+specValue(e.shown))
	}
	return append(lines, m.checkLines(iw, narrow)...)
}

// checkLines are the dry run's answer under the change: refused, pending,
// or the reach, the mode values the change breaks, and what ↵ writes.
func (m *Model) checkLines(iw int, narrow bool) []string {
	e := m.config.edit
	lines := []string{ruleStyle.Render(strings.Repeat("─", iw))}
	back := " back"
	if e.op == opAlternatives {
		back = " back to the list"
	}
	switch {
	case e.checkErr != nil:
		return append(lines, bad.Bold(true).Render("refused  ")+bad.Render(oneLine(e.checkErr.Error())), "", keyStyle.Render("esc")+dim.Render(back))
	case e.outcome == nil:
		return append(lines, dim.Render("checking with a dry run…"))
	}
	o := e.outcome
	lines = append(lines, reachLines(o.Reach, m.config.scopes)...)
	if !o.Changed {
		lines = append(lines, "       "+dim.Render("no change: the file already says this"))
	}
	lines = append(lines, lostRefLines(o.LostModeRefs, iw)...)
	lines = append(lines, "")
	if e.applying {
		return append(lines, accent.Render("writing…"))
	}
	cmd := "set-setting"
	if e.reset {
		cmd = "reset-setting"
	}
	right := dim.Render("dry run ok · zdx config " + cmd)
	if narrow {
		right = ""
	}
	write := accent.Bold(true).Render("↵") + accent.Render(" write")
	if len(o.LostModeRefs) > 0 {
		write = warn.Bold(true).Render("↵") + warn.Render(" write anyway")
	}
	cancel := " cancel"
	if e.op == opAlternatives {
		cancel = " back"
	}
	return append(lines, leftRight(write+keyStyle.Render("   esc")+dim.Render(cancel), right, iw))
}

// reachLines mark each workspace the dry run names: ✓ reads the file's
// value, – keeps a value a layer above it sets, ? does not load. They follow
// the scope order.
func reachLines(r data.Reach, scopes []configScope) []string {
	mark := map[string]string{}
	for _, w := range r.Reads {
		mark[w] = ok.Bold(true).Render("✓ ") + w
	}
	for _, sk := range r.Skips {
		mark[sk.Workspace] = dim.Render("– " + sk.Workspace)
	}
	for _, w := range r.Unknown {
		mark[w] = warn.Bold(true).Render("? ") + warn.Render(w)
	}
	var parts []string
	seen := map[string]bool{}
	for _, s := range scopes {
		if p, found := mark[s.name]; found && !s.global && !seen[s.name] {
			parts, seen[s.name] = append(parts, p), true
		}
	}
	for _, w := range append(append(append([]string{}, r.Reads...), skipNames(r)...), r.Unknown...) {
		if !seen[w] {
			parts, seen[w] = append(parts, mark[w]), true
		}
	}
	if len(parts) == 0 {
		return []string{dim.Render("reach  no listed workspace reads this file")}
	}
	out := []string{dim.Render("reach  ") + strings.Join(parts, "   ")}
	for _, sk := range r.Skips {
		out = append(out, "       "+dim.Render("– "+sk.Workspace+" keeps its own value from "+sk.By))
	}
	if len(r.Unknown) > 0 {
		out = append(out, "       "+warn.Render("? ")+dim.Render("config does not load, reach unknown"))
	}
	return out
}

func skipNames(r data.Reach) []string {
	out := make([]string, len(r.Skips))
	for i, sk := range r.Skips {
		out[i] = sk.Workspace
	}
	return out
}
