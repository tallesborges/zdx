package source_test

import (
	"context"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"syscall"
	"testing"
	"time"

	"github.com/tallesborges/zdx/apps/monitor/internal/source"
	"github.com/tallesborges/zdx/apps/monitor/internal/wire"
)

// TestRealZdxShapes runs a prebuilt zdx (ZDX_MONITOR_TEST_ZDX, never built
// here) in the sandbox home, with no service running there, and decodes
// every surface the monitor reads through the CLI: views via `zdx views`,
// service status, and scheduler jobs (which `zdx` runs with the prebuilt
// zdx-go, ZDX_MONITOR_TEST_GO). It checks that the Go types match what the
// programs write.
func TestRealZdxShapes(t *testing.T) {
	bin, goBin := os.Getenv("ZDX_MONITOR_TEST_ZDX"), os.Getenv("ZDX_MONITOR_TEST_GO")
	if bin == "" || goBin == "" {
		t.Skip("set ZDX_MONITOR_TEST_ZDX to a prebuilt zdx binary and ZDX_MONITOR_TEST_GO to a prebuilt zdx-go")
	}
	t.Setenv("ZDX_GO", goBin)
	home := os.Getenv("ZDX_HOME")
	root := tempDir(t, "r")
	if err := os.MkdirAll(filepath.Join(home, "jobs"), 0o700); err != nil {
		t.Fatal(err)
	}
	job := "---\nschedule: \"0 8 * * *\"\n---\nReport.\n"
	if err := os.WriteFile(filepath.Join(home, "jobs", "daily-report.md"), []byte(job), 0o600); err != nil {
		t.Fatal(err)
	}
	buildIndex(t, bin, home)
	s := source.New(source.Config{Root: root, Home: home, Zdx: bin})
	ctx := context.Background()

	snap, origin, err := s.Snapshot(ctx)
	if err != nil || origin != source.OriginLocal {
		t.Fatalf("snapshot: %v %v", origin, err)
	}
	if len(snap.Services) == 0 || snap.Config == nil || snap.Config.Model == "" {
		t.Fatalf("snapshot %+v", snap)
	}
	if _, _, err := s.ActiveAgents(ctx); err != nil {
		t.Fatalf("agents: %v", err)
	}
	if _, _, err := s.Threads(ctx, "all"); err != nil {
		t.Fatalf("threads: %v", err)
	}
	if u, _, err := s.Usage(ctx, 7); err != nil || u.Days != 7 {
		t.Fatalf("usage: %+v %v", u, err)
	}
	w, _, err := s.Workspaces(ctx)
	if err != nil || len(w.Workspaces) == 0 || len(w.Workspaces[0].Settings) == 0 || w.Global == nil || w.Workspaces[0].Settings[0].Kind != "chat" {
		t.Fatalf("workspaces: %+v %v", w, err)
	}
	for _, st := range w.Workspaces[0].Settings {
		if st.SetHere == nil || *st.SetHere {
			t.Fatalf("a workspace with no overlay sets nothing: %s set_here %v", st.Key, st.SetHere)
		}
	}
	if p, err := s.Picker(ctx, root); err != nil || len(p.Models) == 0 {
		t.Fatalf("picker: %+v %v", p, err)
	}
	spec := "anthropic:claude-sonnet-5@low"
	dry, err := s.ChangeSetting(ctx, source.SettingChange{Key: "title_model", Value: &spec, Workspace: root, DryRun: true})
	if err != nil || !dry.Changed || !dry.DryRun || dry.Setting != nil || len(dry.Reach.Reads) == 0 {
		t.Fatalf("dry run: %+v %v", dry, err)
	}
	if _, err := os.Stat(filepath.Join(root, ".zdx", "config.toml")); !os.IsNotExist(err) {
		t.Fatalf("a dry run wrote the overlay: %v", err)
	}
	wrote, err := s.ChangeSetting(ctx, source.SettingChange{Key: "title_model", Value: &spec, Workspace: root})
	if err != nil || wrote.Setting == nil || string(wrote.Setting.Value) != `"`+spec+`"` || wrote.Setting.Source.Layer != "workspace" ||
		wrote.Setting.SetHere == nil || !*wrote.Setting.SetHere {
		t.Fatalf("write: %+v %v", wrote, err)
	}
	if reset, err := s.ChangeSetting(ctx, source.SettingChange{Key: "title_model", Workspace: root}); err != nil || !reset.Changed {
		t.Fatalf("reset: %+v %v", reset, err)
	}
	overlay := "[[model_modes]]\nname = \"review\"\nprimary = \"p:r\"\n\n[[model_modes]]\nname = \"smart\"\nprimary = \"p:s\"\n\n" +
		"[subagents.overrides.oracle]\nmodel = \"mode:review\"\n"
	if err := os.WriteFile(filepath.Join(root, ".zdx", "config.toml"), []byte(overlay), 0o600); err != nil {
		t.Fatal(err)
	}
	onlySmart := `[{"name":"smart","description":"","primary":"p:s","alternatives":[]}]`
	lost, err := s.ChangeSetting(ctx, source.SettingChange{Key: "model_modes", Value: &onlySmart, Workspace: root, DryRun: true})
	if err != nil || len(lost.LostModeRefs) != 1 || lost.LostModeRefs[0].Key != "subagents.overrides.oracle.model" ||
		lost.LostModeRefs[0].Value != "mode:review" || len(lost.LostModeRefs[0].Workspaces) == 0 {
		t.Fatalf("mode delete dry run: %+v %v", lost, err)
	}
	svc, err := s.Services(ctx)
	if err != nil || len(svc.Services) == 0 || svc.Services[0].Label == "" {
		t.Fatalf("services: %+v %v", svc, err)
	}
	jobs, err := s.Jobs(ctx)
	if err != nil || len(jobs.Jobs) != 1 || jobs.Jobs[0].Name != "daily-report" || jobs.Jobs[0].Schedule == nil ||
		jobs.Jobs[0].Schedule.Kind != "recurring" || jobs.Scheduler.Status == "" {
		t.Fatalf("jobs: %+v %v", jobs, err)
	}
}

// TestRealLocalReadsWithABlockedRootAndAStalledSocket runs a prebuilt zdx
// (ZDX_MONITOR_TEST_ZDX) against a --root whose config layer is a FIFO (a
// read that never returns) and an engine socket that accepts and never
// answers. Every view must answer locally within the probe plus the 2 s
// config bound: agents, threads, a transcript, background processes with
// the config marked unavailable, and usage with the reason; workspaces must
// fail naming the read.
func TestRealLocalReadsWithABlockedRootAndAStalledSocket(t *testing.T) {
	bin := os.Getenv("ZDX_MONITOR_TEST_ZDX")
	if bin == "" {
		t.Skip("set ZDX_MONITOR_TEST_ZDX to a prebuilt zdx binary")
	}
	home := os.Getenv("ZDX_HOME")
	root := tempDir(t, "r")
	if err := os.MkdirAll(filepath.Join(root, ".zdx"), 0o700); err != nil {
		t.Fatal(err)
	}
	if err := syscall.Mkfifo(filepath.Join(root, ".zdx", "config.toml"), 0o600); err != nil {
		t.Fatal(err)
	}
	buildIndex(t, bin, home)
	stalledSocket(t, home)
	s := source.New(source.Config{Root: root, Home: home, Zdx: bin})
	ctx := context.Background()
	within := func(what string, limit time.Duration, f func() (source.Origin, error)) {
		t.Helper()
		started := time.Now()
		origin, err := f()
		if err != nil || origin != source.OriginLocal {
			t.Fatalf("%s: %v %v", what, origin, err)
		}
		if d := time.Since(started); d > limit {
			t.Fatalf("%s took %v", what, d)
		}
	}
	fast := wire.ProbeTimeout + 3*time.Second
	within("agents", fast, func() (source.Origin, error) { _, o, err := s.ActiveAgents(ctx); return o, err })
	within("threads", 3*time.Second, func() (source.Origin, error) { _, o, err := s.Threads(ctx, "all"); return o, err })
	within("transcript", 3*time.Second, func() (source.Origin, error) { _, o, err := s.Thread(ctx, "missing-thread", nil); return o, err })
	within("snapshot", 5*time.Second, func() (source.Origin, error) {
		snap, o, err := s.Snapshot(ctx)
		if err == nil && (snap.Config != nil || snap.ConfigError == nil || !strings.Contains(*snap.ConfigError, "did not return")) {
			err = fmt.Errorf("config %+v error %v", snap.Config, snap.ConfigError)
		}
		return o, err
	})
	within("usage", 5*time.Second, func() (source.Origin, error) {
		u, o, err := s.Usage(ctx, 7)
		if err == nil && (u.ConfigError == nil || u.Days != 7) {
			err = fmt.Errorf("usage %+v", u)
		}
		return o, err
	})
	started := time.Now()
	if _, _, err := s.Workspaces(ctx); err == nil || !strings.Contains(err.Error(), "did not return") || time.Since(started) > 5*time.Second {
		t.Fatalf("workspaces: %v after %v", err, time.Since(started))
	}
}

// buildIndex builds the thread index as the engine would: a local read never
// builds one.
func buildIndex(t *testing.T, bin, home string) {
	t.Helper()
	cmd := exec.Command(bin, "threads", "reindex")
	cmd.Dir = home
	cmd.Env = append(os.Environ(), "ZDX_HOME="+home)
	if out, err := cmd.CombinedOutput(); err != nil {
		t.Fatalf("zdx threads reindex: %v: %s", err, out)
	}
}
