package ui

import (
	"context"
	"strings"
	"sync"
	"testing"
	"time"

	tea "charm.land/bubbletea/v2"

	"github.com/tallesborges/zdx/apps/monitor/internal/data"
	"github.com/tallesborges/zdx/apps/monitor/internal/fixture"
	"github.com/tallesborges/zdx/apps/monitor/internal/source"
)

// tidyBackend is the fixture's Config data with a recorded dry run and
// write, and a reach the test sets.
type tidyBackend struct {
	*fixture.Backend
	mu      sync.Mutex
	changes []source.SettingChange
	reach   data.Reach
	legacy  bool // answer as a service built before set_here
}

func (b *tidyBackend) Workspaces(ctx context.Context) (data.Workspaces, source.Origin, error) {
	w, o, err := b.Backend.Workspaces(ctx)
	if b.legacy {
		clear := func(ss []data.Setting) {
			for i := range ss {
				ss[i].SetHere = nil
			}
		}
		clear(w.Global.Settings)
		for i := range w.Workspaces {
			clear(w.Workspaces[i].Settings)
		}
	}
	return w, o, err
}

func (b *tidyBackend) ChangeSetting(_ context.Context, ch source.SettingChange) (data.ChangeOutcome, error) {
	b.mu.Lock()
	defer b.mu.Unlock()
	b.changes = append(b.changes, ch)
	return data.ChangeOutcome{Key: ch.Key, File: ch.Workspace + "/.zdx/config.toml", DryRun: ch.DryRun, Changed: true, Reach: b.reach}, nil
}

func (b *tidyBackend) recorded() []source.SettingChange {
	b.mu.Lock()
	defer b.mu.Unlock()
	return append([]source.SettingChange(nil), b.changes...)
}

func tidyModel(t *testing.T, width int, legacy bool) (*Model, *tidyBackend) {
	t.Helper()
	clock := func() time.Time { return fixture.Base }
	b := &tidyBackend{Backend: fixture.New(fixture.Full, clock), legacy: legacy}
	m := New(context.Background(), b, Options{Root: "/Users/example/Documents", Home: "/Users/example/.zdx", Now: clock})
	m.Update(tea.WindowSizeMsg{Width: width, Height: 34})
	pump(m, m.refresh(clock()))
	press(m, key("4"))
	openScope(t, m, "Documents")
	return m, b
}

func mustShow(t *testing.T, m *Model, wants ...string) string {
	t.Helper()
	got := plain(m)
	for _, w := range wants {
		if !strings.Contains(got, w) {
			t.Fatalf("missing %q:\n%s", w, got)
		}
	}
	return got
}

// The table marks where each value comes from, splits the thinking level
// into THINK, shows what a mode reference runs, and the strip says what x
// falls back to, from the setting's inherited value and source.
func TestConfigTableShowsSourcesLevelsAndReset(t *testing.T) {
	t.Parallel()
	m, _ := tidyModel(t, 120, false)
	mustShow(t, m,
		"Config   Documents   /Users/example/Documents  cwd", "/ switch workspace",
		"writes .zdx/config.toml  ·  ● 2 overrides  n next",
		"▌ ● model", "  ● handoff_model",
		"mode:deep → claude-cli:claude-opus-5-5    █ max     ● Documents",
		"tldr_model                gemini:gemini-3.8-flash                   ▂ low     ○ global",
		"· default",
		"── model ", "● set here  ·  overrides openai-codex:gpt-6-astra@high from global",
		"x reset → openai-codex:gpt-6-astra@high (global)",
	)
	if strings.Contains(plain(m), "Default") {
		t.Fatal("the Default line repeats the model row")
	}
	if foot := lastLine(plain(m)); !strings.Contains(foot, "↵ edit  x reset  n next override  / switch workspace") {
		t.Fatalf("footer %q", foot)
	}
}

// A row this file does not set has nothing to reset: the strip and footer
// say so, and x runs no dry run.
func TestConfigResetNeedsAValueInThisFile(t *testing.T) {
	t.Parallel()
	m, b := tidyModel(t, 120, false)
	selectRow(t, m, "tldr_model")
	got := mustShow(t, m, "○ from global", "↵ set it in this file", "x  nothing to reset in this file")
	if foot := lastLine(got); strings.Contains(foot, "x reset") {
		t.Fatalf("footer offers reset: %q", foot)
	}
	press(m, key("x"))
	if m.config.edit != nil || len(b.recorded()) != 0 {
		t.Fatalf("x on an inherited row: edit %v, changes %v", m.config.edit, b.recorded())
	}
	mustShow(t, m, "! nothing to reset: this file does not set tldr_model")
	press(m, key("j"))
	if strings.Contains(plain(m), "nothing to reset:") {
		t.Fatal("the notice lasts until the next key")
	}
}

// The confirm shows the value before and after and every workspace the dry
// run names; ↵ writes, the row gets a ✓ until the next key.
func TestConfigConfirmShowsReachAndSaveMark(t *testing.T) {
	t.Parallel()
	m, b := tidyModel(t, 120, false)
	b.reach = data.Reach{Reads: []string{"Documents"}, Skips: []struct {
		Workspace string `json:"workspace"`
		By        string `json:"by"`
	}{{Workspace: "example-app", By: "example-app"}}, Unknown: []string{"zdx"}}
	selectRow(t, m, "handoff_model")
	press(m, key("x"))
	mustShow(t, m, "Reset handoff_model  in Documents",
		"- claude-cli:claude-sonnet-5-5@medium",
		"+ removed · falls back to gemini:gemini-3.8-flash from global",
		"reach  ✓ Documents   ? zdx   – example-app",
		"– example-app keeps its own value from example-app",
		"? config does not load, reach unknown",
		"dry run ok · zdx config reset-setting")
	if w := b.recorded(); len(w) != 1 || !w[0].DryRun || w[0].Value != nil {
		t.Fatalf("dry run %+v", w)
	}
	press(m, special(tea.KeyEnter))
	if w := b.recorded(); len(w) != 2 || w[1].DryRun || w[1].Key != "handoff_model" || w[1].Workspace != "/Users/example/Documents" {
		t.Fatalf("write %+v", w)
	}
	mustShow(t, m, "✓ reset handoff_model in .zdx/config.toml", "✓ Documents")
	press(m, key("k"))
	if got := plain(m); strings.Contains(got, "✓ Documents") || strings.Contains(got, "✓ reset") {
		t.Fatalf("the save mark lasts until the next key:\n%s", got)
	}
}

// The picker shows what each mode runs in this scope and marks the
// current value; a set on an inherited row says the file does not set it.
func TestConfigPickerMarksTheCurrentValue(t *testing.T) {
	t.Parallel()
	m, _ := tidyModel(t, 120, false)
	press(m, special(tea.KeyEnter))
	got := mustShow(t, m, "Edit model  in Documents", "now   mode:deep → claude-cli:claude-opus-5-5@max",
		"mode:fast  → claude-cli:claude-sonnet-5-5  ▄ medium", "5 levels ›", "no levels")
	for _, l := range strings.Split(got, "\n") {
		if strings.Contains(l, "mode:deep  →") && !strings.Contains(l, "● now") {
			t.Fatalf("the current mode is not marked: %q", l)
		}
	}
	press(m, special(tea.KeyEscape))
	openScope(t, m, "example-app")
	mustShow(t, m, "writes .zdx/config.toml (new file)  ·  no overrides", "↵ set it here (creates the file)")
	press(m, special(tea.KeyEnter))
	press(m, special(tea.KeyEnter)) // mode:fast
	mustShow(t, m, "model                                              .zdx/config.toml new file",
		"- not set here · uses mode:deep from Documents", "+ mode:fast")
}

// A scope whose config does not load says so and lists nothing.
func TestConfigBrokenScope(t *testing.T) {
	t.Parallel()
	m, _ := tidyModel(t, 120, false)
	openScope(t, m, "zdx")
	got := mustShow(t, m, "writes .zdx/config.toml  ·  does not load",
		"! parse .zdx/config.toml: expected `=` at line 4", "No settings: this scope's config does not load")
	if strings.Contains(got, "SETTING") || strings.Contains(got, "set here") {
		t.Fatalf("a broken scope shows rows:\n%s", got)
	}
	if foot := lastLine(got); strings.Contains(foot, "edit") || strings.Contains(foot, "reset") {
		t.Fatalf("footer %q", foot)
	}
}

// Below 96 columns rows drop the provider; the strip keeps the full spec.
func TestConfigNarrowDropsTheProvider(t *testing.T) {
	t.Parallel()
	m, _ := tidyModel(t, 80, false)
	got := mustShow(t, m, "deep → claude-opus-5-5    █ max", "── model claude-cli:claude-opus-5-5@max", "● here ○ inherited")
	if strings.Contains(got, "mode:deep") || strings.Contains(got, "gemini:gemini-3.8-flash ") {
		t.Fatalf("narrow rows keep the provider:\n%s", got)
	}
}

// n and N step through the settings the workspace overrides, wrapping; a
// workspace with none says so. The picker counts each workspace's
// overrides.
func TestConfigNextOverride(t *testing.T) {
	t.Parallel()
	m, _ := tidyModel(t, 120, false)
	step := func(k, want string) {
		t.Helper()
		press(m, key(k))
		if r := m.config.selectedRow(); r == nil || r.id != want {
			t.Fatalf("%s selects %+v, want %s", k, r, want)
		}
	}
	step("n", "handoff_model")
	step("n", "model")
	step("N", "handoff_model")
	press(m, key("/"))
	mustShow(t, m, "Documents     /Users/example/Documents                    shown  ● 2 overrides",
		"example-app", "no overrides", "does not load", "12 set")
	press(m, special(tea.KeyEscape))
	openScope(t, m, "example-app")
	press(m, key("n"))
	mustShow(t, m, "! nothing to jump to: .zdx/config.toml sets no setting")
	if foot := lastLine(plain(m)); strings.Contains(foot, "next override") {
		t.Fatalf("footer offers n with no overrides: %q", foot)
	}
}

// A service built before set_here: no marks or counts are guessed, and x
// still runs the dry run (Rust says whether the file changes).
func TestConfigWithoutSetHereGuessesNothing(t *testing.T) {
	t.Parallel()
	m, b := tidyModel(t, 120, true)
	got := plain(m)
	for _, no := range []string{"● Documents", "○ global", "set here  ·", "override", "n next", "nothing to reset"} {
		if strings.Contains(got, no) {
			t.Fatalf("unknown set_here shows %q:\n%s", no, got)
		}
	}
	mustShow(t, m, "from Documents", "x reset removes it from this file")
	selectRow(t, m, "tldr_model")
	press(m, key("x"))
	if w := b.recorded(); len(w) != 1 || !w[0].DryRun {
		t.Fatalf("x must ask Rust: %+v", w)
	}
}
