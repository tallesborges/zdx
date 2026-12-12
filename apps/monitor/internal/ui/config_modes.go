package ui

import (
	"encoding/json"
	"slices"
	"strconv"
	"strings"

	tea "charm.land/bubbletea/v2"

	"github.com/tallesborges/zdx/apps/monitor/internal/data"
)

// modeOp is what a mode list edit changes. Every op writes the whole list
// (`zdx config set-setting model_modes`) with only that change, after the
// same dry run as any other edit. Rust validates the list and reports the
// `mode:` values a change leaves without their mode.
type modeOp int

const (
	opNone modeOp = iota
	opPrimary
	opAdd
	opDescription
	opAlternatives
	opDelete
)

// part names what the op changes, for the confirm box.
func (o modeOp) part() string {
	switch o {
	case opAdd:
		return "new mode"
	case opDescription:
		return "description"
	case opAlternatives:
		return "alternatives"
	case opDelete:
		return "delete"
	}
	return "primary"
}

func cloneModes(in []data.ModeView) []data.ModeView {
	out := make([]data.ModeView, len(in))
	for i, md := range in {
		md.Alternatives = append([]string(nil), md.Alternatives...)
		out[i] = md
	}
	return out
}

// modesValue is the JSON value `set-setting model_modes` takes.
func modesValue(modes []data.ModeView) (string, error) {
	type mode struct {
		Name         string   `json:"name"`
		Description  string   `json:"description"`
		Primary      string   `json:"primary"`
		Alternatives []string `json:"alternatives"`
	}
	out := make([]mode, len(modes))
	for i, md := range modes {
		out[i] = mode{Name: md.Name, Description: md.Description, Primary: md.Primary, Alternatives: md.Alternatives}
		if out[i].Alternatives == nil {
			out[i].Alternatives = []string{}
		}
	}
	raw, err := json.Marshal(out)
	return string(raw), err
}

// target is the mode the edit is about: the deleted one as the tab showed
// it, else the edited copy.
func (e *configEdit) target() data.ModeView {
	if e.op == opDelete {
		return e.setting.Modes[e.mode]
	}
	return e.modes[e.mode]
}

// nowValue is the picker's "now" line.
func (e *configEdit) nowValue(r *configRow) string {
	switch e.op {
	case opAdd:
		return dim.Render("new mode ") + modeStyle.Render(e.target().Name)
	case opAlternatives:
		if alts := e.modes[e.mode].Alternatives; e.alt < len(alts) {
			return specValue(alts[e.alt]) + dim.Render("  alternative "+strconv.Itoa(e.alt+1))
		}
		return dim.Render("new alternative")
	}
	return fullValue(r)
}

func (e *configEdit) modeTitle() string {
	verb := "Edit "
	switch e.op {
	case opAdd:
		verb = "Add "
	case opDelete:
		verb = "Delete "
	}
	title := bold.Render(verb + "mode")
	if e.mode >= 0 {
		title += " " + modeStyle.Bold(true).Render(e.target().Name)
	}
	if e.op == opDescription || e.op == opAlternatives {
		title += bold.Render(" " + e.op.part())
	}
	return title
}

// modeDone is the notice after a write, or "" for other edits.
func (e *configEdit) modeDone() string {
	if e.mode < 0 {
		return ""
	}
	name := e.target().Name
	switch e.op {
	case opAdd:
		return "added mode " + name
	case opDelete:
		return "deleted mode " + name
	case opDescription, opAlternatives:
		return "changed the " + e.op.part() + " of mode " + name
	}
	return ""
}

// startModeEdit starts a mode list edit on the selected row: add a mode
// (the modes row or any mode row), or change or delete the selected mode.
func (m *Model) startModeEdit(op modeOp) tea.Cmd {
	t := &m.config
	r, s := t.selectedRow(), t.scope()
	if r == nil || s == nil || r.setting.Kind != "modes" {
		return nil
	}
	if m.configWriter() == nil {
		t.notice, t.noticeBad = "this backend cannot write config", true
		return nil
	}
	if op != opAdd && r.mode < 0 {
		t.notice, t.noticeBad = "pick a mode row first", true
		return nil
	}
	st := r.setting
	m.configGen++
	e := &configEdit{gen: m.configGen, scope: *s, key: st.Key, label: st.Label, row: r.id, setting: *st, mode: r.mode, modes: cloneModes(st.Modes), op: op}
	t.edit = e
	switch op {
	case opAdd:
		e.mode, e.stage = -1, stageName
	case opDescription:
		e.stage, e.text = stageDescription, e.modes[e.mode].Description
	case opAlternatives:
		e.stage = stageAlternatives
	case opDelete:
		e.modes = append(e.modes[:e.mode], e.modes[e.mode+1:]...)
		e.row = st.Key
		return m.checkModes()
	}
	return nil
}

// checkModes runs the dry run of the edited list.
func (m *Model) checkModes() tea.Cmd {
	e := m.config.edit
	value, err := modesValue(e.modes)
	if err != nil {
		e.stage, e.checkErr = stageConfirm, err
		return nil
	}
	return m.checkChange(&value)
}

// pickedForMode puts a picked spec in the edited list: a new or changed
// alternative goes back to the list; a primary goes to the dry run.
func (m *Model) pickedForMode(spec string) tea.Cmd {
	e := m.config.edit
	md := &e.modes[e.mode]
	if e.op == opAlternatives {
		if e.alt < len(md.Alternatives) {
			md.Alternatives[e.alt] = spec
		} else {
			md.Alternatives = append(md.Alternatives, spec)
			e.alt = len(md.Alternatives) - 1
		}
		e.stage, e.filter, e.list = stageAlternatives, "", listState{}
		e.alts.selected = e.alt
		return nil
	}
	md.Primary = spec
	e.shown = spec
	return m.checkModes()
}

// pickModel opens the model picker, reusing a list already loaded.
func (m *Model) pickModel() tea.Cmd {
	e := m.config.edit
	if e.picker != nil && e.loadErr == nil {
		e.stage, e.filter, e.list = stagePick, "", listState{}
		return nil
	}
	return m.loadPicker()
}

// modeEditKey handles keys in the name, description, and alternatives
// steps (esc is handled by configEditKey).
func (m *Model) modeEditKey(msg tea.KeyPressMsg) tea.Cmd {
	e := m.config.edit
	key := msg.String()
	if e.stage == stageAlternatives {
		return m.alternativesKey(key)
	}
	switch key {
	case "enter":
		text := strings.TrimSpace(e.text)
		if e.stage == stageName {
			if text == "" {
				return nil
			}
			e.modes = append(e.modes, data.ModeView{Name: text})
			e.mode, e.text, e.stage = len(e.modes)-1, "", stageDescription
			e.row = e.key + "#" + text
			return nil
		}
		e.modes[e.mode].Description = text
		if e.op == opAdd {
			return m.pickModel()
		}
		return m.checkModes()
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
	return nil
}

// alternativesKey edits the ordered alternatives of one mode: change, add,
// remove, move, then s checks the list with a dry run.
func (m *Model) alternativesKey(key string) tea.Cmd {
	e := m.config.edit
	md := &e.modes[e.mode]
	n := len(md.Alternatives)
	sel := e.alts.selected
	switch key {
	case "enter":
		e.alt = min(sel, n)
		return m.pickModel()
	case "a":
		e.alt = n
		return m.pickModel()
	case "d", "x", "delete", "backspace":
		if sel < n {
			md.Alternatives = append(md.Alternatives[:sel], md.Alternatives[sel+1:]...)
			e.alts.selected = min(sel, max(len(md.Alternatives)-1, 0))
		}
	case "K", "shift+up":
		if sel > 0 && sel < n {
			md.Alternatives[sel-1], md.Alternatives[sel] = md.Alternatives[sel], md.Alternatives[sel-1]
			e.alts.selected--
		}
	case "J", "shift+down":
		if sel+1 < n {
			md.Alternatives[sel+1], md.Alternatives[sel] = md.Alternatives[sel], md.Alternatives[sel+1]
			e.alts.selected++
		}
	case "s":
		return m.checkModes()
	default:
		e.alts.key(key, n, 9)
	}
	return nil
}

// modeEditLines are the box lines of the name, description, and
// alternatives steps.
func (m *Model) modeEditLines(iw int) []string {
	e := m.config.edit
	var lines []string
	switch e.stage {
	case stageName:
		names := make([]string, len(e.modes))
		for i, md := range e.modes {
			names[i] = modeStyle.Render(md.Name)
		}
		have := dim.Render("none yet")
		if len(names) > 0 {
			have = strings.Join(names, dim.Render(", "))
		}
		lines = append(lines,
			dim.Render("modes        ")+have, "",
			dim.Render("name         ")+accent.Render(e.text+"▏"),
			dim.Render("             agents pick it as mode:<name>"), "",
			keyStyle.Render("↵")+dim.Render(" next: description  ")+keyStyle.Render("esc")+dim.Render(" cancel"))
	case stageDescription:
		next := " next: primary model"
		if e.op != opAdd {
			lines = append(lines, dim.Render("now          ")+orNone(e.target().Description))
			next = " check"
		}
		lines = append(lines, "",
			dim.Render("description  ")+accent.Render(e.text+"▏"),
			dim.Render("             when to use it; the orchestrator prompt shows it"), "",
			keyStyle.Render("↵")+dim.Render(next+"  ")+keyStyle.Render("esc")+dim.Render(" cancel"))
	case stageAlternatives:
		md := e.modes[e.mode]
		lines = append(lines, dim.Render("primary  ")+specValue(md.Primary),
			dim.Render("         in order; picked on purpose, never automatically"),
			ruleStyle.Render(strings.Repeat("─", iw)))
		if len(md.Alternatives) == 0 {
			lines = append(lines, dim.Render("  no alternatives"))
		} else {
			lefts, rights := make([]string, len(md.Alternatives)), make([]string, len(md.Alternatives))
			for i, a := range md.Alternatives {
				lefts[i] = dim.Render(strconv.Itoa(i+1)+"  ") + specValue(a)
			}
			lines = append(lines, listLines(lefts, rights, &e.alts, 9, iw)...)
		}
		if !slices.Equal(md.Alternatives, e.setting.Modes[e.mode].Alternatives) {
			lines = append(lines, "", warn.Render("edited, not written yet"))
		}
		lines = append(lines, "",
			keyStyle.Render("↵")+dim.Render(" change  ")+keyStyle.Render("a")+dim.Render(" add  ")+keyStyle.Render("d")+dim.Render(" remove  ")+
				keyStyle.Render("K/J")+dim.Render(" move  ")+keyStyle.Render("s")+dim.Render(" check  ")+keyStyle.Render("esc")+dim.Render(" cancel"))
	}
	return lines
}

// modeDiffLines are the confirm box's before and after for a mode edit.
func (e *configEdit) modeDiffLines(iw int) []string {
	st := &e.setting
	minus, plus := bad.Bold(true).Render("- "), ok.Bold(true).Render("+ ")
	var lines []string
	if here, known := setHere(st); known && !here && len(st.Modes) > 0 {
		lines = append(lines, warn.Render("this file sets no modes yet"),
			dim.Render("the write puts the whole edited list here; it stops following "+st.Source.Label), "")
	}
	switch e.op {
	case opAdd:
		md := e.target()
		lines = append(lines, plus+modeStyle.Render(md.Name)+"  "+specValue(md.Primary))
		if md.Description != "" {
			lines = append(lines, "  "+dim.Render(md.Description))
		}
	case opDescription:
		lines = append(lines, minus+orNone(st.Modes[e.mode].Description), plus+orNone(e.target().Description))
	case opAlternatives:
		lines = append(lines, minus+altsText(st.Modes[e.mode].Alternatives), plus+altsText(e.target().Alternatives))
	case opDelete:
		md := e.target()
		lines = append(lines, minus+modeStyle.Render(md.Name)+"  "+specValue(md.Primary))
		if len(e.modes) == 0 {
			if e.scope.global {
				lines = append(lines, plus+dim.Render("no modes left in this file"))
			} else {
				il, _ := inheritedLabel(st)
				lines = append(lines, plus+dim.Render("last mode: the list leaves this file · the modes from "+il+" apply"))
			}
		}
	}
	return lines
}

// lostRefLines warn about the `mode:` values the change leaves without
// their mode, as Rust's dry run reports them.
func lostRefLines(refs []data.LostModeRef, iw int) []string {
	if len(refs) == 0 {
		return nil
	}
	out := []string{"", warn.Bold(true).Render("! still used: ") + warn.Render("these values name a mode this change removes")}
	for _, r := range refs {
		out = append(out, "  "+r.Key+dim.Render(" = ")+specValue(r.Value),
			"    "+dim.Render("set in "+r.SetIn+" · read by "+strings.Join(r.Workspaces, ", ")))
	}
	return append(out, "  "+dim.Render("they fail when next used until they name another mode"))
}

func orNone(s string) string {
	if s == "" {
		return dim.Render("(no description)")
	}
	return s
}

func altsText(alts []string) string {
	if len(alts) == 0 {
		return dim.Render("no alternatives")
	}
	parts := make([]string, len(alts))
	for i, a := range alts {
		parts[i] = dim.Render(strconv.Itoa(i+1)+" ") + specValue(a)
	}
	return strings.Join(parts, dim.Render(", "))
}
