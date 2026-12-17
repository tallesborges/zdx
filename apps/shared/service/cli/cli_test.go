package cli

import (
	"encoding/json"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"testing"
	"time"

	"github.com/tallesborges/zdx/apps/shared/sandbox"
	"github.com/tallesborges/zdx/apps/shared/service"
)

func TestMain(m *testing.M) { os.Exit(sandbox.Main(m.Run)) }

type result struct {
	code           int
	stdout, stderr string
}

// host is a Host on a temp home whose launchctl is a script that records
// its calls (and fails `print`, so nothing is loaded).
func host(t *testing.T) (*service.Host, string) {
	t.Helper()
	dir, err := os.MkdirTemp("", "c")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { os.RemoveAll(dir) })
	dir, _ = filepath.EvalSymlinks(dir)
	calls := filepath.Join(dir, "calls")
	launchctl := filepath.Join(dir, "launchctl")
	script := "#!/bin/sh\necho \"$*\" >> '" + calls + "'\n[ \"$1\" = print ] && exit 1\nexit 0\n"
	if err := os.WriteFile(launchctl, []byte(script), 0o755); err != nil {
		t.Fatal(err)
	}
	h := &service.Host{Home: filepath.Join(dir, "u"), ZdxHome: filepath.Join(dir, "z"), UID: 501,
		Launchd: service.Launchctl{Program: launchctl}, Timing: service.DefaultTiming}
	if err := os.MkdirAll(filepath.Join(h.ZdxHome, "run"), 0o777); err != nil {
		t.Fatal(err)
	}
	return h, calls
}

func run(h *service.Host, args ...string) result {
	var out, errb strings.Builder
	code := Run(h, args, &out, &errb)
	return result{code, out.String(), errb.String()}
}

func write(t *testing.T, path, content string) {
	t.Helper()
	if err := os.MkdirAll(filepath.Dir(path), 0o777); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(path, []byte(content), 0o644); err != nil {
		t.Fatal(err)
	}
}

func activeRun(t *testing.T, h *service.Host) {
	t.Helper()
	b, _ := json.Marshal(map[string]any{"pid": os.Getpid(), "started_at": time.Now().UTC().Format(time.RFC3339Nano), "thread_id": "t", "surface": "test", "model": "m"})
	write(t, filepath.Join(h.ZdxHome, "run", "agents", "active.json"), string(b))
}

func supervisedBot(t *testing.T, h *service.Host) {
	t.Helper()
	pid := strconv.Itoa(os.Getpid())
	write(t, filepath.Join(h.ZdxHome, "run", "bot.pid"), pid)
	write(t, filepath.Join(h.ZdxHome, "run", "bot.supervised"), pid)
}

func TestUsageErrors(t *testing.T) {
	h, _ := host(t)
	for _, args := range [][]string{
		{}, {"--root", "/r"}, {"--root", "/r", "nope"}, {"--root", "/r", "restart", "--queue", "--force"},
		{"--root", "/r", "restart", "--json"}, {"--root", "/r", "status", "bot"}, {"--root", "/r", "logs", "--lines", "x"},
		{"--root", "/r", "stop", "--bogus"},
	} {
		if r := run(h, args...); r.code != 2 || !strings.HasPrefix(r.stderr, "zdx-go service:") {
			t.Fatalf("%v: %+v", args, r)
		}
	}
	if r := run(h, "--root", "/r", "restart", "monitor"); r.code != 1 || r.stderr != "unknown service 'monitor' (expected: bot, scheduler, engine, all)\n" {
		t.Fatal(r)
	}
}

func TestEvalIsExplicitAndNeverCallsLaunchd(t *testing.T) {
	t.Parallel()
	h, calls := host(t)
	for _, verb := range []string{"status", "stop"} {
		r := run(h, verb, "eval", "--json")
		var s service.EvalState
		if r.code != 0 || json.Unmarshal([]byte(r.stdout), &s) != nil || s.Service != "eval" || s.Status != "stopped" {
			t.Fatal(r)
		}
	}
	for _, args := range [][]string{{"install", "eval"}, {"restart", "eval"}, {"stop", "eval", "--force"}, {"start", "eval", "--port", "65536"}} {
		if r := run(h, args...); r.code == 0 {
			t.Fatal(args, r)
		}
	}
	if r := run(h, "status", "--json"); r.code != 0 || strings.Contains(r.stdout, "eval") {
		t.Fatal(r)
	}
	if _, err := os.Stat(calls); !os.IsNotExist(err) {
		t.Fatal("unexpected launchctl call")
	}
}

// --help anywhere before `--` prints the usage, which lists every command
// and flag; after `--` it is a target.
func TestHelpPrintsUsage(t *testing.T) {
	h, _ := host(t)
	for _, args := range [][]string{{"--root", "/", "--help"}, {"--root", "/", "restart", "bot", "--help"}, {"--root", "/", "help"}} {
		if r := run(h, args...); r.code != 0 || !strings.Contains(r.stdout, "restart [TARGET] [--force | --queue") || r.stderr != "" {
			t.Fatalf("%v: %+v", args, r)
		}
	}
	if r := run(h, "--root", "/", "stop", "--", "--help"); r.code != 1 || !strings.Contains(r.stderr, "unknown service '--help'") {
		t.Fatal(r)
	}
}

// A blocked restart or stop names the ways forward; restart-peers --json
// answers a refusal as `blocked`, and a failed restart is an error.
func TestRefusalsNameTheWaysForward(t *testing.T) {
	h, calls := host(t)
	if r := run(h, "--root", "/r", "restart-peers", "--json"); r.code != 1 || !strings.Contains(r.stderr, "not installed") {
		t.Fatal(r)
	}
	activeRun(t, h)
	r := run(h, "--root", "/r", "restart", "bot")
	if r.code != 1 || r.stderr != "restart blocked: 1 active agent run is still running; queue it with `--queue`, wait for active work to finish, or retry with `--force` to interrupt it\n" {
		t.Fatal(r)
	}
	if r := run(h, "--root", "/r", "restart", "bot", "--force"); r.code != 1 || !strings.Contains(r.stderr, "run `zdx service install bot` first") {
		t.Fatal(r)
	}
	if r := run(h, "--root", "/r", "restart", "all", "--force"); r.code != 1 || !strings.Contains(r.stderr, "run `zdx service install bot` first") {
		t.Fatal(r)
	}
	r = run(h, "--root", "/r", "restart-peers", "--json")
	if r.code != 0 || r.stdout != `{"outcome":"blocked","text":"restart blocked: 1 active agent run is still running"}`+"\n" {
		t.Fatal(r)
	}
	if r := run(h, "--root", "/r", "restart-peers"); r.code != 1 || r.stderr != "restart blocked: 1 active agent run is still running\n" {
		t.Fatal(r)
	}
	write(t, h.PlistPath(service.Bot), "x")
	if r := run(h, "--root", "/r", "stop", "bot"); r.code != 1 || !strings.HasSuffix(r.stderr, "; wait for it to finish, or retry with `--force` to drop it\n") {
		t.Fatal(r)
	}
	if _, err := os.Stat(calls); err == nil {
		t.Fatal("a refusal reached launchctl")
	}
}

func TestQueueRecordsMergesAndReports(t *testing.T) {
	h, _ := host(t)
	t.Setenv("ZDX_THREAD_ID", "telegram--100-topic-7")
	if r := run(h, "--root", "/r", "restart", "--queue"); r.code != 1 || !strings.Contains(r.stderr, "bot service is not running") {
		t.Fatal(r)
	}
	supervisedBot(t, h)
	r := run(h, "--root", "/r", "restart", "scheduler", "--queue")
	if r.code != 0 || r.stdout != "Restart queued for scheduler.\nThe bot performs it as soon as no agent run is active (0 active now). Check with `zdx service status`.\n" {
		t.Fatal(r)
	}
	os.Unsetenv("ZDX_THREAD_ID")
	if r := run(h, "--root", "/r", "restart", "bot", "--queue"); !strings.Contains(r.stdout, "already queued; it now covers bot, scheduler") {
		t.Fatal(r)
	}
	r = run(h, "--root", "/r", "restart", "all", "--queue", "--json", "--thread", "telegram--100-topic-8")
	var got struct {
		ActiveRuns     *int  `json:"active_runs"`
		AlreadyPending *bool `json:"already_pending"`
		Request        struct {
			Services []string `json:"services"`
			ThreadID string   `json:"thread_id"`
		} `json:"request"`
	}
	if err := json.Unmarshal([]byte(r.stdout), &got); err != nil || *got.ActiveRuns != 0 || !*got.AlreadyPending ||
		strings.Join(got.Request.Services, ",") != "bot,scheduler,engine" || got.Request.ThreadID != "telegram--100-topic-8" {
		t.Fatal(r, err)
	}
	if !strings.HasPrefix(r.stdout, `{"active_runs":0,"already_pending":true,"request":{"requested_at":"`) {
		t.Fatal(r.stdout)
	}
	r = run(h, "--root", "/r", "status", "--json")
	if !strings.Contains(r.stdout, `"thread_id": "telegram--100-topic-8"`) {
		t.Fatal(r)
	}
	// An empty --thread is no thread, without falling back to the variable.
	t.Setenv("ZDX_THREAD_ID", "telegram--100-topic-9")
	os.Remove(filepath.Join(h.ZdxHome, "run", "restart-queue.json"))
	r = run(h, "--root", "/r", "restart", "bot", "--queue", "--json", "--thread", "")
	if !strings.Contains(r.stdout, `"thread_id":null`) {
		t.Fatal(r)
	}
}

func TestRunQueuedRestartJSONAndText(t *testing.T) {
	h, _ := host(t)
	if r := run(h, "--root", "/r", "run-queued-restart", "--json"); r.stdout != `{"status":"none","restart_bot":false,"restarted":[],"thread_id":null,"message":null}`+"\n" {
		t.Fatal(r)
	}
	if r := run(h, "--root", "/r", "run-queued-restart"); r.stdout != "none\n" {
		t.Fatal(r)
	}
}

func TestStatusObserveLeavesAStalePIDFile(t *testing.T) {
	h, _ := host(t)
	pidFile := filepath.Join(h.ZdxHome, "run", "engine.pid")
	write(t, pidFile, "999999")
	if r := run(h, "--root", "/r", "status", "--json", "--observe"); r.code != 0 || !strings.Contains(r.stdout, `"status": "stopped"`) {
		t.Fatal(r)
	}
	if _, err := os.Stat(pidFile); err != nil {
		t.Fatal("observe removed the PID file")
	}
	run(h, "--root", "/r", "status")
	if _, err := os.Stat(pidFile); err == nil {
		t.Fatal("status kept a stale PID file")
	}
}

// Every program is checked before any service is installed: a missing one,
// a zdx bot program, or --program for several services writes nothing.
func TestInstallChecksEveryProgramFirst(t *testing.T) {
	h, calls := host(t)
	root := t.TempDir()
	if r := run(h, "--root", root, "install"); r.code != 1 || !strings.Contains(r.stderr, ".local/bin/zdx-go not found") || !strings.Contains(r.stderr, "just go-install") {
		t.Fatal(r)
	}
	zdx := filepath.Join(h.Home, "zdx")
	write(t, zdx, "")
	if r := run(h, "--root", root, "install", "bot", "--program", zdx); !strings.Contains(r.stderr, "runs the Go gateway, not zdx") {
		t.Fatal(r)
	}
	if r := run(h, "--root", root, "install", "all", "--program", zdx); !strings.Contains(r.stderr, "--program sets one service's program; install `all` without it, or name one service") {
		t.Fatal(r)
	}
	if _, err := os.Stat(filepath.Join(h.Home, "Library", "LaunchAgents")); err == nil {
		t.Fatal("a plist was written")
	}
	if _, err := os.Stat(calls); err == nil {
		t.Fatal("a refusal reached launchctl")
	}
}

func TestLogs(t *testing.T) {
	h, _ := host(t)
	write(t, h.LogPath(service.Scheduler, false), "1\n2\n3\n")
	r := run(h, "--root", "/r", "logs", "scheduler", "--lines", "2")
	if r.code != 0 || r.stdout != "── "+h.LogPath(service.Scheduler, false)+" ──\n2\n3\n" {
		t.Fatal(r)
	}
}

// After `--` a target is never a flag: `stop -- --force` is an unknown
// service, not a forced stop of every service.
func TestATargetAfterDashDashIsNeverAFlag(t *testing.T) {
	h, calls := host(t)
	for _, s := range service.All {
		write(t, h.PlistPath(s), "x")
	}
	activeRun(t, h)
	if r := run(h, "--root", "/", "stop", "--", "--force"); r.code != 1 || !strings.Contains(r.stderr, "unknown service '--force'") {
		t.Fatal(r)
	}
	if r := run(h, "--root", "/", "restart", "--force", "--", "--queue"); r.code != 1 || !strings.Contains(r.stderr, "unknown service '--queue'") {
		t.Fatal(r)
	}
	if _, err := os.Stat(calls); err == nil {
		t.Fatal("reached launchctl")
	}
	if r := run(h, "--root", "/", "logs", "--lines", "18446744073709551615", "--", "bot"); r.code != 0 {
		t.Fatal(r)
	}
}
