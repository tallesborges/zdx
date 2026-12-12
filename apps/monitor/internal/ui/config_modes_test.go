package ui

import (
	"context"
	"encoding/json"
	"strings"
	"testing"

	tea "charm.land/bubbletea/v2"

	"github.com/tallesborges/zdx/apps/monitor/internal/data"
	"github.com/tallesborges/zdx/apps/monitor/internal/source"
)

// modesFake answers like configFake, and reports a lost reference when the
// written list no longer has the mode "deep" (as Rust does for a subagent
// override on mode:deep). With noModes the scope has no modes at all.
type modesFake struct {
	*configFake
	noModes bool
	// notHere marks the workspace's modes as inherited (set_here false).
	notHere bool
}

func (f *modesFake) Workspaces(ctx context.Context) (data.Workspaces, source.Origin, error) {
	w, o, err := f.configFake.Workspaces(ctx)
	if f.notHere {
		sets := w.Workspaces[0].Settings
		for i := range sets {
			if sets[i].Kind == "modes" {
				here := false
				sets[i].SetHere = &here
			}
		}
	}
	if f.noModes {
		for _, sets := range [][]data.Setting{w.Global.Settings, w.Workspaces[0].Settings} {
			for i := range sets {
				if sets[i].Kind == "modes" {
					sets[i].Modes, sets[i].Value = nil, []byte("null")
				}
			}
		}
	}
	return w, o, err
}

func (f *modesFake) ChangeSetting(ctx context.Context, ch source.SettingChange) (data.ChangeOutcome, error) {
	out, err := f.configFake.ChangeSetting(ctx, ch)
	if ch.Key == "model_modes" && ch.Value != nil && !strings.Contains(*ch.Value, `"name":"deep"`) {
		out.LostModeRefs = []data.LostModeRef{{Key: "subagents.overrides.oracle.model", Value: "mode:deep", SetIn: "global", Workspaces: []string{"global", "proj"}}}
	}
	return out, err
}

func modesModel(t *testing.T, noModes bool) (*Model, *configFake) {
	t.Helper()
	return modesModelWith(t, &modesFake{noModes: noModes})
}

func modesModelWith(t *testing.T, f *modesFake) (*Model, *configFake) {
	t.Helper()
	m, base := configModel(t)
	f.configFake = base
	m.backend = f
	press(m, key("r"))
	return m, base
}

func typeText(m *Model, s string) {
	for _, r := range s {
		press(m, key(string(r)))
	}
}

// writtenModes decodes the one mode list written.
func writtenModes(t *testing.T, f *configFake) []map[string]any {
	t.Helper()
	w := f.written()
	if len(w) != 1 || w[0].Key != "model_modes" || w[0].Value == nil {
		t.Fatalf("writes %+v", w)
	}
	var out []map[string]any
	if err := json.Unmarshal([]byte(*w[0].Value), &out); err != nil {
		t.Fatal(err)
	}
	return out
}

func names(modes []map[string]any) string {
	var out []string
	for _, md := range modes {
		out = append(out, md["name"].(string))
	}
	return strings.Join(out, ",")
}

// a adds a mode: name, description, primary, then the dry run and the
// write of the whole list with the new mode last.
func TestConfigModeAdd(t *testing.T) {
	t.Parallel()
	m, f := modesModel(t, false)
	selectRow(t, m, "model_modes")
	press(m, key("a"))
	mustShow(t, m, "Add mode", "modes        fast, deep", "agents pick it as mode:<name>")
	press(m, special(tea.KeyEnter)) // an empty name does nothing
	typeText(m, "review")
	press(m, special(tea.KeyEnter))
	typeText(m, "code review")
	press(m, special(tea.KeyEnter))
	if e := m.config.edit; e == nil || e.stage != stagePick || len(e.entries()) != 2 {
		t.Fatalf("expected the model picker without modes: %+v", e)
	}
	press(m, special(tea.KeyDown))
	press(m, special(tea.KeyEnter)) // p:fixed
	mustShow(t, m, "model_modes · review new mode", "+ review  p:fixed", "code review", "↵ write")
	press(m, special(tea.KeyEnter))
	got := writtenModes(t, f)
	if names(got) != "fast,deep,review" || got[2]["primary"] != "p:fixed" || got[2]["description"] != "code review" {
		t.Fatalf("modes %v", got)
	}
	if got[0]["description"] != "quick" || got[0]["alternatives"].([]any)[0] != "p:b" {
		t.Fatalf("other modes changed: %v", got[0])
	}
	mustShow(t, m, "✓ added mode review in .zdx/config.toml")
}

// e edits one mode's description and keeps everything else.
func TestConfigModeDescription(t *testing.T) {
	t.Parallel()
	m, f := modesModel(t, false)
	selectRow(t, m, "model_modes#fast")
	press(m, key("e"))
	mustShow(t, m, "Edit mode fast description", "now          quick")
	for range "quick" {
		press(m, special(tea.KeyBackspace))
	}
	typeText(m, "cheap checks")
	press(m, special(tea.KeyEnter))
	mustShow(t, m, "- quick", "+ cheap checks")
	press(m, special(tea.KeyEnter))
	got := writtenModes(t, f)
	if names(got) != "fast,deep" || got[0]["description"] != "cheap checks" || got[0]["primary"] != "p:a@low" {
		t.Fatalf("modes %v", got)
	}
}

// l edits the ordered alternatives: add, move, remove, change, then s
// checks; esc from the check returns to the list with the edits kept.
func TestConfigModeAlternatives(t *testing.T) {
	t.Parallel()
	m, f := modesModel(t, false)
	selectRow(t, m, "model_modes#fast")
	press(m, key("l"))
	mustShow(t, m, "Edit mode fast alternatives", "1  p:b", "s check")
	press(m, key("a"))
	press(m, special(tea.KeyEscape)) // the picker goes back to the list
	if e := m.config.edit; e == nil || e.stage != stageAlternatives {
		t.Fatalf("esc in the picker must return to the list: %+v", e)
	}
	press(m, key("a"))
	press(m, special(tea.KeyDown))
	press(m, special(tea.KeyEnter)) // p:fixed
	mustShow(t, m, "1  p:b", "2  p:fixed", "edited, not written yet")
	press(m, key("K")) // p:fixed first
	press(m, key("a"))
	press(m, special(tea.KeyEnter)) // p:a has levels
	press(m, special(tea.KeyDown))
	press(m, special(tea.KeyEnter)) // p:a@high, added last
	press(m, special(tea.KeyUp))
	press(m, key("d")) // removes p:b
	press(m, key("s"))
	mustShow(t, m, "- 1 p:b", "+ 1 p:fixed, 2 p:a@high", "esc back")
	press(m, special(tea.KeyEscape))
	if e := m.config.edit; e == nil || e.stage != stageAlternatives || len(f.written()) != 0 {
		t.Fatalf("esc from the check must keep the list: %+v", e)
	}
	press(m, key("s"))
	press(m, special(tea.KeyEnter))
	got := writtenModes(t, f)
	alts, _ := json.Marshal(got[0]["alternatives"])
	if string(alts) != `["p:fixed","p:a@high"]` || names(got) != "fast,deep" || got[1]["primary"] != "p:a@max" {
		t.Fatalf("modes %v", got)
	}
}

// d deletes one mode after a dry run that warns about the values still
// naming it; esc cancels with nothing written and the rows unchanged. The
// delete key on a mode row deletes that mode; x still resets the list.
func TestConfigModeDeleteWarnsAndCancels(t *testing.T) {
	t.Parallel()
	m, f := modesModel(t, false)
	selectRow(t, m, "model_modes#deep")
	press(m, key("d"))
	mustShow(t, m, "Delete mode deep", "model_modes · deep delete", "- deep  p:a@max",
		"! still used:", "subagents.overrides.oracle.model = mode:deep", "set in global · read by global, proj", "↵ write anyway")
	press(m, special(tea.KeyEscape))
	if m.config.edit != nil || len(f.written()) != 0 {
		t.Fatal("esc must cancel without a write")
	}
	if ids := strings.Join(m.config.ids(), " "); !strings.Contains(ids, "model_modes#deep") {
		t.Fatalf("a cancelled delete changed the rows: %s", ids)
	}

	selectRow(t, m, "model_modes#fast")
	press(m, special(tea.KeyDelete))
	got := plain(m)
	if !strings.Contains(got, "Delete mode fast") || strings.Contains(got, "still used") {
		t.Fatalf("delete key on a mode row:\n%s", got)
	}
	press(m, special(tea.KeyEnter))
	if got := writtenModes(t, f); names(got) != "deep" {
		t.Fatalf("modes %v", got)
	}
	mustShow(t, m, "✓ deleted mode fast")

	selectRow(t, m, "model_modes#deep")
	press(m, key("x"))
	mustShow(t, m, "Reset every mode", "- 2 modes from global", "+ removed · the modes from default apply")
}

// A scope with no modes shows the modes row alone: e, l, and d need a mode
// row, and a adds the first mode.
func TestConfigModeAddFirst(t *testing.T) {
	t.Parallel()
	m, f := modesModel(t, true)
	for _, id := range m.config.ids() {
		if strings.HasPrefix(id, "model_modes#") {
			t.Fatalf("unexpected mode row %s", id)
		}
	}
	selectRow(t, m, "model_modes")
	mustShow(t, m, "a add a mode")
	for _, k := range []string{"e", "l", "d"} {
		press(m, key(k))
		if m.config.edit != nil {
			t.Fatalf("%s opened an edit without a mode row", k)
		}
	}
	press(m, key("a"))
	mustShow(t, m, "modes        none yet")
	typeText(m, "smart")
	press(m, special(tea.KeyEnter))
	press(m, special(tea.KeyEnter)) // no description
	press(m, special(tea.KeyDown))
	press(m, special(tea.KeyEnter)) // p:fixed
	press(m, special(tea.KeyEnter))
	if got := writtenModes(t, f); names(got) != "smart" || got[0]["description"] != "" {
		t.Fatalf("modes %v", got)
	}
}

// A workspace that inherits its modes says the edit writes the whole list
// into its own file.
func TestConfigModeEditInWorkspaceThatInheritsModes(t *testing.T) {
	t.Parallel()
	m, f := modesModelWith(t, &modesFake{notHere: true})
	selectRow(t, m, "model_modes#deep")
	press(m, key("e"))
	typeText(m, "hard tasks")
	press(m, special(tea.KeyEnter))
	mustShow(t, m, "this file sets no modes yet", "the write puts the whole edited list here; it stops following global", "+ hard tasks")
	press(m, special(tea.KeyEnter))
	if got := writtenModes(t, f); names(got) != "fast,deep" || got[1]["description"] != "hard tasks" || f.written()[0].Workspace != "/r" {
		t.Fatalf("modes %v", got)
	}
}
