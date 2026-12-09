package service

import (
	"errors"
	"os"
	"path/filepath"
	"runtime"
	"strings"
	"testing"
)

// fakePair writes a zdx-go and a zdx that pass Stage's checks: versions,
// and a `coordinator check` that accepts its runner unless the runner's
// directory holds a file named refuse.
func fakePair(t *testing.T, dir string) (zdx, zdxGo string) {
	t.Helper()
	zdx, zdxGo = filepath.Join(dir, "zdx"), filepath.Join(dir, "zdx-go")
	exe(t, zdx, `case "$*" in --version) echo "zdx 0.0.0-test";; "engine launch --help") echo launch;; *) exit 2;; esac`)
	exe(t, zdxGo, `case "$1" in version) echo "zdx-go 0.0.0-test";;
coordinator) if [ -e '`+dir+`/refuse' ]; then echo "refused" >&2; exit 1; fi; echo "runner $5 serves this coordinator";;
*) exit 2;; esac`)
	return zdx, zdxGo
}

// stageSign is the identity the tests stage with: ad hoc on macOS (a
// copied script loses the signature an extended attribute held; no
// keychain is used), none elsewhere.
func stageSign() string {
	if runtime.GOOS == "darwin" {
		return "-"
	}
	return ""
}

func TestGenerationsStageUseAndPrune(t *testing.T) {
	t.Parallel()
	h, _ := testHost(t)
	zdx, zdxGo := fakePair(t, filepath.Join(h.Home, "build"))
	root := h.DefaultGenerations()
	stage := func(id string) error {
		_, err := h.Stage(StageOptions{Generations: root, ID: id, Zdx: zdx, ZdxGo: zdxGo, Sign: stageSign()})
		return err
	}
	for _, bad := range []string{"", "current", "../x", ".hidden", "a/b"} {
		if stage(bad) == nil {
			t.Fatalf("staged id %q", bad)
		}
	}
	if err := stage("A"); err != nil {
		t.Fatal(err)
	}
	if err := stage("B"); err != nil {
		t.Fatal(err)
	}
	if stage("A") == nil {
		t.Fatal("staged A twice")
	}
	gens, err := h.Generations(root)
	if err != nil || len(gens) != 2 || gens[0].ID != "A" || gens[0].Current || gens[0].Manifest == nil ||
		gens[0].Manifest.Files[0].Version != "zdx-go 0.0.0-test" || !strings.Contains(gens[0].Manifest.Check, "serves this coordinator") {
		t.Fatalf("%+v %v", gens, err)
	}
	entries, _ := os.ReadDir(generationsDir(root))
	for _, e := range entries {
		if strings.HasPrefix(e.Name(), ".") {
			t.Fatalf("a stage left %s", e.Name())
		}
	}
	if err := os.WriteFile(filepath.Join(gens[0].Path, "zdx"), []byte("x"), 0o755); err == nil && os.Geteuid() != 0 {
		t.Fatal("a staged binary is writable")
	}
	if _, err := h.CheckGeneration(root); err == nil {
		t.Fatal("a root without current passed")
	}
	if prev, err := h.Use(root, "A"); err != nil || prev != "" {
		t.Fatalf("%q %v", prev, err)
	}
	if prev, err := h.Use(root, "B"); err != nil || prev != "A" {
		t.Fatalf("%q %v", prev, err)
	}
	if _, err := h.Use(root, "C"); err == nil {
		t.Fatal("used a missing generation")
	}
	if g, err := h.CheckGeneration(root); err != nil || g.ID != "B" {
		t.Fatalf("%+v %v", g, err)
	}
	if err := h.Prune(root, "B"); err == nil {
		t.Fatal("pruned the current generation")
	}
	if err := h.Prune(root, "A"); err != nil {
		t.Fatal(err)
	}
	if gens, _ := h.Generations(root); len(gens) != 1 || !gens[0].Current {
		t.Fatalf("%+v", gens)
	}
	// A pair that fails the check is never staged.
	write(t, filepath.Join(h.Home, "build", "refuse"), "")
	if err := stage("D"); err == nil || !strings.Contains(err.Error(), "coordinator check") {
		t.Fatalf("a refused pair: %v", err)
	}
}

// legacyRustEnginePlist is the engine plist a build with the removed Rust
// engine service wrote: `zdx --root ROOT engine serve`.
func legacyRustEnginePlist(h *Host, program, root string) string {
	return h.renderPlist(Engine, program, []string{"--root", root, "engine", "serve"}, root)
}

func TestTheEnginePlistRunsTheCoordinatorAndALegacyOneIsOutdated(t *testing.T) {
	t.Parallel()
	h := fixtureHost()
	plist := h.RenderPlist(Engine, "/Users/x/.local/bin/zdx", "/Users/x/projects")
	if !strings.Contains(plist, "exec '/Users/x/.local/bin/zdx' '--root' '/Users/x/projects' 'engine' 'launch' '--generations' '/Users/x/.local/lib/zdx'") {
		t.Fatal(plist)
	}
	l, err := ParseLaunch(plist)
	if err != nil || l.Root != "/Users/x/projects" || l.Generations != "/Users/x/.local/lib/zdx" || l.IsOutdated(Engine) {
		t.Fatalf("%+v %v", l, err)
	}
	other, _ := ParseLaunch(h.renderPlist(Engine, "/Users/x/.local/bin/zdx", cliArgs(Engine, "/Users/x/projects", "/elsewhere"), "/Users/x/projects"))
	if other.Generations != "/elsewhere" || other.IsOutdated(Engine) {
		t.Fatalf("another install root stays: %+v", other)
	}
	legacy, err := ParseLaunch(legacyRustEnginePlist(h, "/Users/x/.local/bin/zdx", "/Users/x/projects"))
	if err != nil || legacy.Generations != "" || !legacy.IsOutdated(Engine) {
		t.Fatalf("a Rust engine plist must be outdated: %+v %v", legacy, err)
	}
	if l.ProcessType != "Standard" {
		t.Fatalf("the engine runs at normal priority: %+v", l)
	}
	background, _ := ParseLaunch(strings.Replace(plist, "<string>Standard</string>", "<string>Background</string>", 1))
	if background.ProcessType != "Background" || !background.IsOutdated(Engine) {
		t.Fatalf("a Background engine plist must be outdated: %+v", background)
	}
	if bot, _ := ParseLaunch(h.RenderPlist(Bot, "/Users/x/.local/bin/zdx-go", "/Users/x/projects")); bot.ProcessType != "Background" || bot.IsOutdated(Bot) {
		t.Fatalf("the bot stays Background: %+v", bot)
	}
	scheduler := h.RenderPlist(Scheduler, "/Users/x/.local/bin/zdx", "/Users/x/projects")
	if l, _ := ParseLaunch(scheduler); l.ProcessType != "Standard" || l.IsOutdated(Scheduler) {
		t.Fatalf("job runs at normal priority: %+v", l)
	}
	if l, _ := ParseLaunch(strings.Replace(scheduler, "<string>Standard</string>", "<string>Background</string>", 1)); !l.IsOutdated(Scheduler) {
		t.Fatalf("a Background scheduler plist must be outdated: %+v", l)
	}
}

func TestTheEngineInstallIsCheckedAndGuarded(t *testing.T) {
	t.Parallel()
	h, l := testHost(t)
	zdx, zdxGo := fakePair(t, filepath.Join(h.Home, "build"))
	program := h.DefaultProgram()
	exe(t, program, `case "$*" in "engine launch --help") echo launch;; *) exit 2;; esac`)
	root := h.DefaultGenerations()
	// A legacy Rust engine plist is installed, as an older build left it.
	write(t, h.PlistPath(Engine), legacyRustEnginePlist(h, program, h.Home))
	// No current generation: refused before anything changes.
	if _, err := h.Install(Engine, program, h.Home); err == nil || !strings.Contains(err.Error(), "not changed") {
		t.Fatalf("%v", err)
	}
	if ll, _ := h.InstalledLaunch(Engine); ll.Generations != "" {
		t.Fatal("a refused install rewrote the plist")
	}
	if _, err := h.Stage(StageOptions{Generations: root, ID: "A", Zdx: zdx, ZdxGo: zdxGo, Sign: stageSign()}); err != nil {
		t.Fatal(err)
	}
	if _, err := h.Use(root, "A"); err != nil {
		t.Fatal(err)
	}
	// An older zdx without the launcher: refused.
	old := filepath.Join(h.Home, "old-zdx")
	exe(t, old, "exit 2")
	if _, err := h.InstallEngine(old, h.Home, root, false); err == nil || !strings.Contains(err.Error(), "engine launch") {
		t.Fatalf("%v", err)
	}
	// A running engine with an active run: the reinstall is guarded.
	writePID(t, h, "engine", liveChild(t))
	activeRun(t, h)
	_, err := h.Install(Engine, program, h.Home)
	var blocked *Blocked
	if !errors.As(err, &blocked) || blocked.Action != "reinstall engine" {
		t.Fatalf("%v", err)
	}
	if ll, _ := h.InstalledLaunch(Engine); ll.Generations != "" {
		t.Fatal("a guarded reinstall rewrote the plist")
	}
	_ = os.Remove(h.runPath("engine.pid"))
	if _, err := h.Install(Engine, program, h.Home); !errors.As(err, &blocked) {
		t.Fatalf("an active run without an engine: %v", err)
	}
	calls := len(l.Calls())
	if _, err := h.InstallEngine(program, h.Home, root, true); err == nil || !strings.Contains(err.Error(), "did not answer") {
		t.Fatalf("nothing answered, yet the install reported success: %v", err)
	}
	if ll, _ := h.InstalledLaunch(Engine); ll == nil || ll.Generations != root {
		t.Fatal("the forced install did not write the coordinator plist")
	}
	if got := strings.Join(l.Calls()[calls:], ";"); !strings.Contains(got, "bootout gui/501/dev.zdx.engine") || !strings.Contains(got, "bootstrap gui/501") {
		t.Fatal(got)
	}
	if c := h.Report().Services[2].Coordinator; c == nil || c.Current != "A" || c.Running != "" {
		t.Fatalf("%+v", c)
	}
}

// A restart finds a legacy Rust engine plist outdated and installs the Go
// coordinator of the default install root in its place; with no current
// generation it changes nothing and says how to stage one.
func TestARestartAdoptsALegacyRustEnginePlist(t *testing.T) {
	t.Parallel()
	h, _ := testHost(t)
	zdx, zdxGo := fakePair(t, filepath.Join(h.Home, "build"))
	program := h.DefaultProgram()
	exe(t, program, `case "$*" in "engine launch --help") echo launch;; *) exit 2;; esac`)
	write(t, h.PlistPath(Engine), legacyRustEnginePlist(h, program, h.Home))
	if _, err := h.Restart([]Service{Engine}, false); err == nil || !strings.Contains(err.Error(), "generation-install") {
		t.Fatalf("without a generation: %v", err)
	}
	if ll, _ := h.InstalledLaunch(Engine); ll.Generations != "" {
		t.Fatal("a refused adoption rewrote the plist")
	}
	root := h.DefaultGenerations()
	if _, err := h.Stage(StageOptions{Generations: root, ID: "A", Zdx: zdx, ZdxGo: zdxGo, Sign: stageSign()}); err != nil {
		t.Fatal(err)
	}
	if _, err := h.Use(root, "A"); err != nil {
		t.Fatal(err)
	}
	// Nothing serves the socket here: the adoption is written and started,
	// and the missing answer is reported.
	if _, err := h.Restart([]Service{Engine}, false); err == nil || !strings.Contains(err.Error(), "on the Go coordinator, generation A") || !strings.Contains(err.Error(), "did not answer") {
		t.Fatalf("%v", err)
	}
	if ll, _ := h.InstalledLaunch(Engine); ll == nil || ll.Generations != root || ll.IsOutdated(Engine) {
		t.Fatalf("%+v", ll)
	}
}

// A reinstall on another root (the engine's process is replaced) has the
// guard too, and an engine that never answers is
// reported, not taken as installed and ready.
func TestAnEngineReinstallOnAnotherRootIsGuardedAndWaited(t *testing.T) {
	t.Parallel()
	h, _ := testHost(t)
	zdx, zdxGo := fakePair(t, filepath.Join(h.Home, "build"))
	program := h.DefaultProgram()
	exe(t, program, `case "$*" in "engine launch --help") echo launch;; *) exit 2;; esac`)
	root := h.DefaultGenerations()
	if _, err := h.Stage(StageOptions{Generations: root, ID: "A", Zdx: zdx, ZdxGo: zdxGo, Sign: stageSign()}); err != nil {
		t.Fatal(err)
	}
	if _, err := h.Use(root, "A"); err != nil {
		t.Fatal(err)
	}
	write(t, h.PlistPath(Engine), h.RenderPlist(Engine, program, "/elsewhere"))
	activeRun(t, h)
	_, err := h.InstallEngine(program, h.Home, root, false)
	var blocked *Blocked
	if !errors.As(err, &blocked) || blocked.Action != "reinstall engine" {
		t.Fatalf("a reinstall during a run: %v", err)
	}
	if l, _ := h.InstalledLaunch(Engine); l.Root != "/elsewhere" {
		t.Fatal("a guarded reinstall rewrote the plist")
	}
	if _, err := h.InstallEngine(program, h.Home, root, true); err == nil || !strings.Contains(err.Error(), "did not answer") {
		t.Fatalf("an engine that never answers: %v", err)
	}
}
