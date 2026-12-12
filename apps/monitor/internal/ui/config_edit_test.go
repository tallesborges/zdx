package ui

import (
	"context"
	"errors"
	"strings"
	"sync"
	"testing"
	"time"

	tea "charm.land/bubbletea/v2"

	"github.com/tallesborges/zdx/apps/monitor/internal/data"
	"github.com/tallesborges/zdx/apps/monitor/internal/source"
)

// configFake is a backend that can write config: it records every change
// and answers the dry run and the write.
type configFake struct {
	*fake
	mu      sync.Mutex
	changes []source.SettingChange
}

func (f *configFake) Workspaces(context.Context) (data.Workspaces, source.Origin, error) {
	global := data.SettingSource{Label: "global", Layer: "global"}
	modes := data.Setting{Group: "model modes", Key: "model_modes", Label: "modes", Kind: "modes", Value: []byte(`"fast → p:a@low"`), Source: global,
		Modes: []data.ModeView{{Name: "fast", Description: "quick", Primary: "p:a@low", Thinking: "low", Alternatives: []string{"p:b"}}, {Name: "deep", Primary: "p:a@max", Thinking: "max"}}}
	settings := []data.Setting{
		{Group: "core", Key: "model", Label: "model", Kind: "chat", Value: []byte(`"p:a@high"`), Source: global},
		modes,
		{Group: "subagents", Key: "subagents.enabled", Label: "enabled", Kind: "toggle", Value: []byte(`"on"`), Source: global},
	}
	return data.Workspaces{
		Global:     &data.GlobalConfig{Path: "/h/config.toml", Settings: settings},
		Workspaces: []data.Workspace{{Name: "proj", Root: "/r", Current: true, OverlayPath: "/r/.zdx/config.toml", Settings: settings}},
	}, source.OriginSocket, nil
}

func (f *configFake) Picker(context.Context, string) (data.Picker, error) {
	return data.Picker{
		Models: []data.PickerModel{
			{ID: "p:a", Name: "p:a", Specs: map[string]string{"off": "p:a@off", "high": "p:a@high"}},
			{ID: "p:fixed", Name: "p:fixed", Specs: map[string]string{}},
		},
		Modes: []data.PickerMode{{Name: "fast", Ref: "mode:fast"}},
	}, nil
}

func (f *configFake) ChangeSetting(_ context.Context, ch source.SettingChange) (data.ChangeOutcome, error) {
	f.mu.Lock()
	defer f.mu.Unlock()
	f.changes = append(f.changes, ch)
	out := data.ChangeOutcome{Key: ch.Key, File: "/r/.zdx/config.toml", DryRun: ch.DryRun, Changed: true}
	out.Reach.Reads = []string{"proj"}
	return out, nil
}

func (f *configFake) written() []source.SettingChange {
	f.mu.Lock()
	defer f.mu.Unlock()
	var out []source.SettingChange
	for _, ch := range f.changes {
		if !ch.DryRun {
			out = append(out, ch)
		}
	}
	return out
}

// configModel is the Config tab on the workspace "proj"; startConfig leaves
// it where it opens.
func configModel(t *testing.T) (*Model, *configFake) {
	t.Helper()
	m, f := startConfig(t)
	openScope(t, m, "proj")
	return m, f
}

func startConfig(t *testing.T) (*Model, *configFake) {
	t.Helper()
	f := &configFake{fake: &fake{}}
	m, _ := newModel(t, f.fake)
	m.backend = f
	pump(m, m.switchTab(tabConfig))
	return m, f
}

func press(m *Model, msg tea.KeyPressMsg) {
	_, cmd := m.Update(msg)
	pump(m, cmd)
}

func selectRow(t *testing.T, m *Model, id string) {
	t.Helper()
	for i, rid := range m.config.ids() {
		if rid == id {
			m.config.list.selected = i
			return
		}
	}
	t.Fatalf("no row %q in %v", id, m.config.ids())
}

// openScope shows the named scope through the picker: `/`, the name, then
// down to it and ↵.
func openScope(t *testing.T, m *Model, name string) {
	t.Helper()
	press(m, key("/"))
	for _, r := range name {
		press(m, key(string(r)))
	}
	for _, i := range m.config.scopeMatches() {
		if m.config.scopes[i].name == name {
			break
		}
		press(m, special(tea.KeyDown))
	}
	press(m, special(tea.KeyEnter))
	if s := m.config.scope(); m.config.pick != nil || s == nil || s.name != name {
		t.Fatalf("did not open %q: %+v", name, s)
	}
}

// The tab opens on the global config even when started in a workspace; a
// workspace is shown only once the picker opens it, and a refresh keeps it.
func TestConfigOpensOnGlobal(t *testing.T) {
	t.Parallel()
	m, _ := startConfig(t)
	got := mustShow(t, m, "Config   global   every workspace inherits it", "/ switch workspace", "writes /h/config.toml")
	if strings.Contains(got, "proj") {
		t.Fatalf("a workspace is named before it is picked:\n%s", got)
	}
	openScope(t, m, "proj")
	mustShow(t, m, "Config   proj   /r  cwd", "writes .zdx/config.toml (new file)")
	press(m, key("r"))
	if s := m.config.scope(); s.name != "proj" {
		t.Fatalf("a refresh moved to %q", s.name)
	}
}

// Each mode is its own row, and the header names the file an edit writes.
func TestConfigShowsEveryModeAndTheWriteTarget(t *testing.T) {
	t.Parallel()
	m, _ := configModel(t)
	got := plain(m)
	for _, want := range []string{"writes .zdx/config.toml", "├ fast", "└ deep", "█ max"} {
		if !strings.Contains(got, want) {
			t.Fatalf("missing %q:\n%s", want, got)
		}
	}
	selectRow(t, m, "model_modes#fast")
	if got := plain(m); !strings.Contains(got, "quick  ·  or p:b") || !strings.Contains(got, "↵ primary  e description  l alternatives  d delete") {
		t.Fatalf("mode row detail:\n%s", got)
	}
	openScope(t, m, "global")
	if got := plain(m); !strings.Contains(got, "every workspace inherits it") || !strings.Contains(got, "writes /h/config.toml") {
		t.Fatalf("global scope:\n%s", got)
	}
}

// A model pick goes through the level, a dry run, then the write, to the
// scope's own file.
func TestConfigEditPicksAModelThenWritesAfterTheCheck(t *testing.T) {
	t.Parallel()
	m, f := configModel(t)
	selectRow(t, m, "model")
	press(m, special(tea.KeyEnter))
	for _, r := range "p:a" {
		press(m, key(string(r)))
	}
	press(m, special(tea.KeyEnter)) // p:a has levels
	if e := m.config.edit; e == nil || e.stage != stageLevel {
		t.Fatalf("expected the level step: %+v", e)
	}
	press(m, special(tea.KeyDown)) // off, high
	press(m, special(tea.KeyEnter))
	if got := plain(m); !strings.Contains(got, "reach  ✓ proj") || !strings.Contains(got, "+ p:a@high") || !strings.Contains(got, "↵ write") {
		t.Fatalf("confirm:\n%s", got)
	}
	if len(f.written()) != 0 {
		t.Fatal("wrote before the confirm")
	}
	press(m, special(tea.KeyEnter))
	w := f.written()
	if len(w) != 1 || w[0].Key != "model" || *w[0].Value != "p:a@high" || w[0].Workspace != "/r" {
		t.Fatalf("writes %+v", w)
	}
	if m.config.edit != nil || !strings.Contains(plain(m), "✓ wrote model in .zdx/config.toml") {
		t.Fatalf("after the write:\n%s", plain(m))
	}
}

// A model without levels is picked directly; a mode row writes the whole
// list with only its primary changed; esc cancels; x resets.
func TestConfigEditModeToggleAndReset(t *testing.T) {
	t.Parallel()
	m, f := configModel(t)
	selectRow(t, m, "model_modes#deep")
	press(m, special(tea.KeyEnter))
	if e := m.config.edit; e == nil || len(e.entries()) != 2 {
		t.Fatalf("a mode primary offers models only: %+v", e.entries())
	}
	press(m, special(tea.KeyDown))
	press(m, special(tea.KeyEnter)) // p:fixed, no levels
	mustShow(t, m, "model_modes · deep primary", "+ p:fixed")
	press(m, special(tea.KeyEnter))
	w := f.written()
	if len(w) != 1 || w[0].Key != "model_modes" {
		t.Fatalf("writes %+v", w)
	}
	want := `[{"name":"fast","description":"quick","primary":"p:a@low","alternatives":["p:b"]},{"name":"deep","description":"","primary":"p:fixed","alternatives":[]}]`
	if *w[0].Value != want {
		t.Fatalf("modes\n got %s\nwant %s", *w[0].Value, want)
	}

	selectRow(t, m, "subagents.enabled")
	press(m, special(tea.KeyEnter))
	press(m, special(tea.KeyEscape))
	if m.config.edit != nil || len(f.written()) != 1 {
		t.Fatal("esc must cancel without a write")
	}
	press(m, special(tea.KeyEnter))
	press(m, special(tea.KeyEnter))
	if w := f.written(); len(w) != 2 || *w[1].Value != "off" {
		t.Fatalf("toggle %+v", w)
	}

	selectRow(t, m, "model")
	press(m, key("x"))
	press(m, special(tea.KeyEnter))
	if w := f.written(); len(w) != 3 || w[2].Value != nil {
		t.Fatalf("reset %+v", w)
	}
}

// `/` opens the workspace list; typing filters it by name, path, or
// `global`, enter opens one, esc keeps the shown scope. `[` `]` no longer
// change it.
func TestConfigScopePickerFiltersByTyping(t *testing.T) {
	t.Parallel()
	m, _ := startConfig(t)
	if !m.config.scope().global {
		t.Fatalf("starts on %q", m.config.scope().name)
	}
	press(m, key("/"))
	if got := plain(m); !strings.Contains(got, "type a name, path, or file") || !strings.Contains(got, "global") || !strings.Contains(got, "proj") {
		t.Fatalf("picker:\n%s", got)
	}
	for _, r := range "pro" {
		press(m, key(string(r)))
	}
	if n := len(m.config.scopeMatches()); n != 1 {
		t.Fatalf("%d matches for pro", n)
	}
	press(m, special(tea.KeyEnter))
	if m.config.pick != nil || m.config.scope().name != "proj" {
		t.Fatalf("did not open proj: %+v", m.config.scope())
	}

	press(m, key("/"))
	for _, r := range "glob" {
		press(m, key(string(r)))
	}
	press(m, special(tea.KeyEscape))
	if m.config.pick != nil || m.config.scope().name != "proj" {
		t.Fatal("esc must keep the shown scope")
	}
	press(m, key("/"))
	for _, r := range "nothing" {
		press(m, key(string(r)))
	}
	if !strings.Contains(plain(m), "no workspace matches") {
		t.Fatalf("empty filter:\n%s", plain(m))
	}
	press(m, special(tea.KeyEnter))
	if m.config.pick == nil {
		t.Fatal("enter with no match must keep the picker open")
	}
	press(m, special(tea.KeyEscape))
	press(m, key("]"))
	press(m, key("["))
	if m.config.scope().name != "proj" {
		t.Fatalf("[ ] moved to %q", m.config.scope().name)
	}
}

// stalledConfig is a config backend whose reads (picker, dry run) and,
// with holdWrites, writes never answer on their own, as a `zdx` child
// stalled on an unreadable config layer. Each call reports its context.
type stalledConfig struct {
	*configFake
	holdWrites bool
	calls      chan context.Context
	release    chan struct{}
}

func (f *stalledConfig) Picker(ctx context.Context, _ string) (data.Picker, error) {
	f.calls <- ctx
	<-ctx.Done()
	return data.Picker{}, ctx.Err()
}

func (f *stalledConfig) ChangeSetting(ctx context.Context, ch source.SettingChange) (data.ChangeOutcome, error) {
	// Stall the dry run, or with holdWrites only the write.
	if ch.DryRun == f.holdWrites {
		return f.configFake.ChangeSetting(ctx, ch)
	}
	f.calls <- ctx
	select {
	case <-ctx.Done():
		return data.ChangeOutcome{}, ctx.Err()
	case <-f.release:
		return f.configFake.ChangeSetting(ctx, ch)
	}
}

// startAsync runs cmd off the test goroutine, as Bubble Tea does, and
// returns the call it reached.
func startAsync(t *testing.T, f *stalledConfig, cmd tea.Cmd) (context.Context, <-chan []tea.Msg) {
	t.Helper()
	done := make(chan []tea.Msg, 1)
	go func() { done <- runCmd(cmd) }()
	select {
	case ctx := <-f.calls:
		return ctx, done
	case <-time.After(5 * time.Second):
		t.Fatal("the edit never called the backend")
	}
	return nil, nil
}

// esc on an edit whose picker or dry run hangs (a `zdx` child blocked on a
// config read) closes it and stops that read at once, instead of leaving
// the child to its 60 s budget.
func TestConfigEditEscStopsAStalledRead(t *testing.T) {
	t.Parallel()
	for _, row := range []string{"model", "subagents.enabled"} {
		t.Run(row, func(t *testing.T) {
			m, base := configModel(t)
			f := &stalledConfig{configFake: base, calls: make(chan context.Context, 1)}
			m.backend = f
			selectRow(t, m, row)
			_, cmd := m.Update(special(tea.KeyEnter))
			ctx, done := startAsync(t, f, cmd)
			if got := plain(m); !strings.Contains(got, "loading models…") && !strings.Contains(got, "checking with a dry run…") {
				t.Fatalf("expected a pending read:\n%s", got)
			}
			m.Update(special(tea.KeyEscape))
			select {
			case msgs := <-done:
				for _, msg := range msgs {
					m.Update(msg)
				}
			case <-time.After(2 * time.Second):
				t.Fatal("esc must stop the stalled read")
			}
			if !errors.Is(ctx.Err(), context.Canceled) {
				t.Fatalf("read context: %v", ctx.Err())
			}
			if m.config.edit != nil || len(base.written()) != 0 {
				t.Fatalf("edit %+v, writes %+v", m.config.edit, base.written())
			}
			if got := plain(m); !strings.Contains(got, "writes .zdx/config.toml") {
				t.Fatalf("the Config tab must stay usable:\n%s", got)
			}
		})
	}
}

// esc while a write runs closes the edit but never kills the write.
func TestConfigEditEscKeepsARunningWrite(t *testing.T) {
	t.Parallel()
	m, base := configModel(t)
	f := &stalledConfig{configFake: base, holdWrites: true, calls: make(chan context.Context, 1), release: make(chan struct{})}
	m.backend = f
	selectRow(t, m, "subagents.enabled")
	press(m, special(tea.KeyEnter)) // dry run answers
	_, cmd := m.Update(special(tea.KeyEnter))
	ctx, done := startAsync(t, f, cmd)
	m.Update(special(tea.KeyEscape))
	time.Sleep(50 * time.Millisecond)
	if ctx.Err() != nil {
		t.Fatalf("esc cancelled the write: %v", ctx.Err())
	}
	close(f.release)
	<-done
	if w := base.written(); len(w) != 1 || *w[0].Value != "off" {
		t.Fatalf("writes %+v", w)
	}
}
