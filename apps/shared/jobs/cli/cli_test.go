package cli

import (
	"bytes"
	"encoding/json"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"strconv"
	"strings"
	"syscall"
	"testing"
	"time"

	"github.com/tallesborges/zdx/apps/shared/jobs"
	"github.com/tallesborges/zdx/apps/shared/sandbox"
)

func TestMain(m *testing.M) {
	// A fake lookup answers at once, but a loaded machine can take over
	// the production 5s to start its shell. Tests of the bound itself set
	// it with shortLookups.
	schedulerResolveTimeout = 30 * time.Second
	os.Exit(sandbox.Main(m.Run))
}

func write(t *testing.T, path, content string, mode os.FileMode) {
	t.Helper()
	if err := os.MkdirAll(filepath.Dir(path), 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(path, []byte(content), mode); err != nil {
		t.Fatal(err)
	}
}

// fakeResolve is a `zdx` stand-in that answers `jobs resolve` with output
// and saves its stdin and arguments.
func fakeResolve(t *testing.T, output string) (bin, dir string) {
	dir = t.TempDir()
	write(t, filepath.Join(dir, "output"), output, 0o644)
	bin = filepath.Join(dir, "zdx")
	write(t, bin, "#!/bin/sh\necho \"$*\" > \""+dir+"/args\"\ncat > \""+dir+"/stdin\"\ncat \""+dir+"/output\"\n", 0o755)
	return bin, dir
}

type result struct {
	code           int
	stdout, stderr string
}

func zdxJobs(t *testing.T, home string, args ...string) result {
	t.Helper()
	t.Setenv("ZDX_HOME", home)
	var stdout, stderr bytes.Buffer
	code := run(args, &stdout, &stderr)
	return result{code, stdout.String(), stderr.String()}
}

const settings = `{"root":{"path":"/caller","origin":"caller"},"model":{"spec":"fake:model@low","provider":"fake","account":null,"model":"model","thinking":"low","fast":false,"origin":"job","thinking_origin":"job"},"subagent":null}`

func homeWithJobs(t *testing.T) string {
	home := t.TempDir()
	write(t, filepath.Join(home, "jobs", "explicit.md"), "---\nschedule: \"0 8 * * *\"\nmodel: \"fake:model@low\"\n---\nReport.\n", 0o644)
	write(t, filepath.Join(home, "jobs", "typo.md"), "---\nschedul: x\n---\nReport.\n", 0o644)
	return home
}

func TestListJSONMergesStatusAndRustSettings(t *testing.T) {
	home := homeWithJobs(t)
	bin, dir := fakeResolve(t, `{"scheduler":null,"results":[{"settings":`+settings+`,"error":null}]}`)
	r := zdxJobs(t, home, "--root", "/caller", "--zdx", bin, "list", "--json")
	if r.code != 0 {
		t.Fatal(r)
	}
	var list []map[string]json.RawMessage
	if err := json.Unmarshal([]byte(r.stdout), &list); err != nil || len(list) != 2 {
		t.Fatal(r.stdout, err)
	}
	if string(list[0]["name"]) != `"explicit"` || string(list[0]["status"]) != `"scheduled"` ||
		string(list[0]["grace_secs"]) != "600" || string(list[0]["declared_model"]) != `"fake:model@low"` {
		t.Fatal(r.stdout)
	}
	var got, want any
	_ = json.Unmarshal(list[0]["settings"], &got)
	_ = json.Unmarshal([]byte(settings), &want)
	if !jsonEqual(got, want) {
		t.Fatalf("settings changed: %s", list[0]["settings"])
	}
	if string(list[1]["status"]) != `"invalid"` || string(list[1]["schedule"]) != "null" || !strings.Contains(string(list[1]["error"]), "unknown field") {
		t.Fatal(r.stdout)
	}
	args, _ := os.ReadFile(filepath.Join(dir, "args"))
	stdin, _ := os.ReadFile(filepath.Join(dir, "stdin"))
	if strings.TrimSpace(string(args)) != "--root /caller jobs resolve" ||
		string(stdin) != `{"jobs":[{"job":"explicit","model":"fake:model@low","subagent":null,"root":null}]}` {
		t.Fatalf("%s %s", args, stdin)
	}

	text := zdxJobs(t, home, "--zdx", bin, "list")
	if !strings.Contains(text.stdout, "explicit - 0 8 * * * - scheduled, next ") || !strings.Contains(text.stdout, "typo - invalid: ") {
		t.Fatal(text.stdout)
	}
}

func TestListSchedulerPassesTheContextThroughAndSurvivesAResolveFailure(t *testing.T) {
	home := homeWithJobs(t)
	scheduler := `{"status":"unavailable","reason":"scheduler is not running"}`
	bin, dir := fakeResolve(t, `{"scheduler":`+scheduler+`,"results":[{"settings":null,"error":"scheduler settings unavailable: scheduler is not running"}]}`)
	r := zdxJobs(t, home, "--zdx", bin, "list", "--scheduler", "--json")
	var view struct {
		Scheduler json.RawMessage
		Jobs      []map[string]any
		Error     *string
	}
	var compact bytes.Buffer
	if r.code != 0 || json.Unmarshal([]byte(r.stdout), &view) != nil || json.Compact(&compact, view.Scheduler) != nil || compact.String() != scheduler ||
		len(view.Jobs) != 2 || view.Jobs[0]["error"] != "scheduler settings unavailable: scheduler is not running" || view.Error != nil {
		t.Fatal(r)
	}
	if args, _ := os.ReadFile(filepath.Join(dir, "args")); !strings.HasSuffix(strings.TrimSpace(string(args)), "jobs resolve --scheduler") {
		t.Fatal(string(args))
	}

	broken := zdxJobs(t, home, "--zdx", filepath.Join(t.TempDir(), "missing"), "list", "--scheduler", "--json")
	if broken.code != 0 || !strings.Contains(broken.stdout, `"status": "unavailable"`) || !strings.Contains(broken.stdout, "cannot resolve scheduler settings") {
		t.Fatal(broken)
	}
}

// A settings lookup that never answers (its config read stalls) must not
// hold back the job list: jobs and their state come from local files, the
// scheduler is unavailable with the reason, and no job is resolved. The
// stalled child is killed and reaped before the list returns.
func TestListSchedulerStopsAStalledLookup(t *testing.T) {
	home := homeWithJobs(t)
	dir := t.TempDir()
	bin := filepath.Join(dir, "zdx")
	write(t, bin, "#!/bin/sh\necho $$ > \""+dir+"/pid\"\ncat >/dev/null\nexec sleep 30\n", 0o755)
	shortLookups(t, 1500*time.Millisecond)

	start := time.Now()
	r := zdxJobs(t, home, "--zdx", bin, "list", "--scheduler", "--json")
	if took := time.Since(start); took > 3*time.Second {
		t.Fatalf("list waited %s for the stalled lookup", took)
	}
	// Under load the timeout can stop the child before its script records
	// a PID; it then still runs the script, under the fake's path.
	if b, err := os.ReadFile(filepath.Join(dir, "pid")); err == nil {
		if pid, _ := strconv.Atoi(strings.TrimSpace(string(b))); alive(pid) {
			t.Fatalf("the stalled lookup (pid %d) outlived the list", pid)
		}
	}
	if left := running(t, bin); len(left) > 0 {
		t.Fatalf("the stalled lookup outlived the list: %q", left)
	}
	var view struct {
		Scheduler struct{ Status, Reason string }
		Jobs      []map[string]any
		Error     *string
	}
	if r.code != 0 || json.Unmarshal([]byte(r.stdout), &view) != nil || view.Error != nil {
		t.Fatal(r)
	}
	if view.Scheduler.Status != "unavailable" || !strings.Contains(view.Scheduler.Reason, "did not answer within 1.5s") {
		t.Fatal(r.stdout)
	}
	if len(view.Jobs) != 2 {
		t.Fatal(r.stdout)
	}
	explicit := view.Jobs[0]
	if explicit["name"] != "explicit" || explicit["status"] != "scheduled" || explicit["next_run_at"] == nil ||
		explicit["settings"] != nil || !strings.Contains(fmt.Sprint(explicit["error"]), "did not answer within") {
		t.Fatal(r.stdout)
	}
	if view.Jobs[1]["status"] != "invalid" {
		t.Fatal(r.stdout)
	}
}

// A lookup child that outlives its list (one the kernel will not let die
// yet) holds the lookup lock, so later lists start no second child and say
// why; once it exits, lookups run again. The stand-in for a child that does
// not die is a grandchild that keeps the inherited lock.
func TestListSchedulerStartsNoSecondLookupWhileOneLives(t *testing.T) {
	home := homeWithJobs(t)
	dir := t.TempDir()
	bin := filepath.Join(dir, "zdx")
	write(t, bin, "#!/bin/sh\necho run >> \""+dir+"/calls\"\nsleep 30 >/dev/null 2>&1 &\necho $! > \""+dir+"/pid\"\ncat >/dev/null\nexec sleep 30\n", 0o755)
	// The child must start its grandchild before the timeout stops it: the
	// production bound, as a loaded machine can take seconds to start a
	// shell.
	shortLookups(t, 5*time.Second)
	var holder int
	t.Cleanup(func() {
		if holder > 0 {
			_ = syscall.Kill(holder, syscall.SIGKILL)
		}
	})

	first := zdxJobs(t, home, "--zdx", bin, "list", "--scheduler", "--json")
	holder = readPID(t, filepath.Join(dir, "pid"))
	if first.code != 0 || !strings.Contains(first.stdout, "did not answer within") || !alive(holder) {
		t.Fatal(first)
	}
	start := time.Now()
	second := zdxJobs(t, home, "--zdx", bin, "list", "--scheduler", "--json")
	if took := time.Since(start); took > time.Second {
		t.Fatalf("a busy lookup lock held the list for %s", took)
	}
	if second.code != 0 || !strings.Contains(second.stdout, "has not exited yet") || !strings.Contains(second.stdout, `"status": "scheduled"`) {
		t.Fatal(second)
	}
	if calls, _ := os.ReadFile(filepath.Join(dir, "calls")); strings.Count(string(calls), "run") != 1 {
		t.Fatalf("a second lookup started: %q", calls)
	}

	_ = syscall.Kill(holder, syscall.SIGKILL)
	deadline := time.Now().Add(5 * time.Second)
	for alive(holder) && time.Now().Before(deadline) {
		time.Sleep(10 * time.Millisecond)
	}
	schedulerResolveTimeout = 30 * time.Second
	healthy, _ := fakeResolve(t, `{"scheduler":{"status":"available","context":{"source":"running","root":"/scheduler","config_dir":"/scheduler","pid":1,"started_at":null,"note":null}},"results":[{"settings":`+settings+`,"error":null}]}`)
	third := zdxJobs(t, home, "--zdx", healthy, "list", "--scheduler", "--json")
	if third.code != 0 || !strings.Contains(third.stdout, `"status": "available"`) || strings.Contains(third.stdout, "has not exited") {
		t.Fatal(third)
	}
}

// shortLookups sets the lookup timeout and makes the other lookup bounds
// short for one test.
func shortLookups(t *testing.T, lookup time.Duration) {
	timeout, grace, wait := schedulerResolveTimeout, resolveStopGrace, resolveLockWait
	schedulerResolveTimeout, resolveStopGrace, resolveLockWait = lookup, time.Second, 100*time.Millisecond
	t.Cleanup(func() { schedulerResolveTimeout, resolveStopGrace, resolveLockWait = timeout, grace, wait })
}

func readPID(t *testing.T, path string) int {
	t.Helper()
	b, err := os.ReadFile(path)
	if err != nil {
		t.Fatal(err)
	}
	pid, err := strconv.Atoi(strings.TrimSpace(string(b)))
	if err != nil {
		t.Fatal(err)
	}
	return pid
}

// running lists the live processes whose command line names path.
func running(t *testing.T, path string) []string {
	t.Helper()
	out, err := exec.Command("ps", "-A", "-o", "stat=,command=").Output()
	if err != nil {
		t.Fatal(err)
	}
	var found []string
	for _, line := range strings.Split(string(out), "\n") {
		if stat, command, _ := strings.Cut(strings.TrimSpace(line), " "); !strings.HasPrefix(stat, "Z") && strings.Contains(command, path) {
			found = append(found, line)
		}
	}
	return found
}

// alive: the process exists and is not a zombie waiting to be reaped.
func alive(pid int) bool {
	if syscall.Kill(pid, 0) != nil {
		return false
	}
	out, err := exec.Command("ps", "-o", "stat=", "-p", strconv.Itoa(pid)).Output()
	return err == nil && !strings.HasPrefix(strings.TrimSpace(string(out)), "Z")
}

// `list --scheduler --observe` asks the lookup to change nothing; without
// `--scheduler` the flag is a usage error.
func TestListSchedulerObservePassesThrough(t *testing.T) {
	home := homeWithJobs(t)
	bin, dir := fakeResolve(t, `{"scheduler":{"status":"unavailable","reason":"scheduler is not running"},"results":[{"settings":null,"error":"x"}]}`)
	if r := zdxJobs(t, home, "--zdx", bin, "list", "--scheduler", "--json", "--observe"); r.code != 0 {
		t.Fatal(r)
	}
	if args, _ := os.ReadFile(filepath.Join(dir, "args")); !strings.HasSuffix(strings.TrimSpace(string(args)), "jobs resolve --scheduler --observe") {
		t.Fatal(string(args))
	}
	if r := zdxJobs(t, home, "--zdx", bin, "list", "--observe"); r.code != 2 || !strings.Contains(r.stderr, "--observe needs --scheduler") {
		t.Fatal(r)
	}
}

func TestValidateReportsEveryProblem(t *testing.T) {
	home := homeWithJobs(t)
	bin, _ := fakeResolve(t, `{"scheduler":null,"results":[{"settings":null,"error":"prepare job run: load subagent 'missing'"}]}`)
	r := zdxJobs(t, home, "--zdx", bin, "validate")
	if r.code != 1 || !strings.Contains(r.stderr, "2 of 2 job(s) failed validation") || !strings.Contains(r.stderr, "- explicit: prepare job run") ||
		!strings.Contains(r.stderr, "typo (") {
		t.Fatal(r)
	}
	ok := t.TempDir()
	write(t, filepath.Join(ok, "jobs", "explicit.md"), "---\nschedule: \"0 8 * * *\"\n---\nReport.\n", 0o644)
	bin, _ = fakeResolve(t, `{"scheduler":null,"results":[{"settings":`+settings+`,"error":null}]}`)
	r = zdxJobs(t, ok, "--zdx", bin, "validate")
	if r.code != 0 || !strings.Contains(r.stdout, "Validated 1 job(s).") ||
		!strings.Contains(r.stdout, "- explicit (user): schedule=0 8 * * *, status=scheduled, grace_secs=600, model=fake:model@low [job], root=/caller [caller], subagent=<default>, timeout_secs=<default>, max_retries=0") {
		t.Fatal(r)
	}
}

func TestRunsFiltersByJobAndFinishedDate(t *testing.T) {
	home := t.TempDir()
	write(t, filepath.Join(home, "jobs_runs.jsonl"),
		`{"job":"morning-report","trigger":"manual","attempt":1,"max_attempts":1,"started_at":"2026-02-11T08:00:00Z","finished_at":"2026-02-11T08:00:01Z","duration_ms":1000,"ok":true,"error":null,"schedule":"0 8 * * *","model":"gemini:gemini-2.5-flash"}
{"job":"morning-report","run_id":"r2","trigger":"scheduler","attempt":1,"max_attempts":1,"started_at":"2026-02-12T08:00:00+00:00","finished_at":"2026-02-12T08:00:01+00:00","duration_ms":1000,"ok":false,"outcome":"failed","error":"boom","scheduled_for":"2026-02-12T08:00:00+00:00"}
{"job":"other","trigger":"manual","attempt":1,"max_attempts":1,"started_at":"2026-02-11T08:00:00Z","finished_at":"2026-02-11T08:00:01Z","duration_ms":1,"ok":true}
`, 0o644)
	r := zdxJobs(t, home, "runs", "morning-report")
	if r.code != 0 || !strings.Contains(r.stdout, "morning-report | manual | ok | 1000ms | attempt 1/1 | thread -") ||
		!strings.Contains(r.stdout, "| scheduler | failed |") || !strings.Contains(r.stdout, "  error: boom") || strings.Contains(r.stdout, "other") {
		t.Fatal(r)
	}
	r = zdxJobs(t, home, "runs", "--date", "2026-02-12", "--json")
	var records []jobs.RunRecord
	if r.code != 0 || json.Unmarshal([]byte(r.stdout), &records) != nil || len(records) != 1 || *records[0].RunID != "r2" {
		t.Fatal(r)
	}
	for args, want := range map[string]string{
		"--date-start 2026-02-12 --date-end 2026-02-11": "--date-start must be on or before --date-end",
		"--date 2026-13-01":                             "expected YYYY-MM-DD",
	} {
		if r := zdxJobs(t, home, append([]string{"runs"}, strings.Fields(args)...)...); r.code != 1 || !strings.Contains(r.stderr, want) {
			t.Errorf("%s: %+v", args, r)
		}
	}
	if r := zdxJobs(t, t.TempDir(), "runs"); r.stdout != "No job runs found.\n" {
		t.Fatal(r)
	}
}

func TestSetModelEditsOnlyTheModelLine(t *testing.T) {
	home := t.TempDir()
	path := filepath.Join(home, "jobs", "paused.md")
	original := "---\n# paused: no schedule\ntimeout_secs: 60\n---\nDo the thing.\n"
	write(t, path, original, 0o644)
	r := zdxJobs(t, home, "set-model", "paused", "claude-cli@work:claude-opus-5@high")
	if r.code != 0 || r.stdout != "paused: model = claude-cli@work:claude-opus-5@high\n" {
		t.Fatal(r)
	}
	if b, _ := os.ReadFile(path); string(b) != strings.Replace(original, "timeout_secs: 60\n---", "timeout_secs: 60\nmodel: \"claude-cli@work:claude-opus-5@high\"\n---", 1) {
		t.Fatal(string(b))
	}
	if r := zdxJobs(t, home, "set-model", "paused", "--clear"); r.code != 0 || !strings.Contains(r.stdout, "model cleared") {
		t.Fatal(r)
	}
	for _, args := range [][]string{{"set-model", "paused"}, {"set-model", "paused", "bad \"spec"}, {"set-model", "nope", "--clear"}} {
		if r := zdxJobs(t, home, args...); r.code == 0 {
			t.Errorf("%v succeeded", args)
		}
	}
	if b, _ := os.ReadFile(path); string(b) != original {
		t.Fatal(string(b))
	}
}

func TestRunExitsBusyWhileTheJobIsLocked(t *testing.T) {
	home := t.TempDir()
	write(t, filepath.Join(home, "jobs", "busy.md"), "---\n---\nWork.\n", 0o644)
	lock, err := jobs.Home{Dir: home}.TryLock("busy")
	if err != nil || lock == nil {
		t.Fatal(err)
	}
	defer lock.Release()
	r := zdxJobs(t, home, "--no-thread", "--zdx", "/bin/false", "run", "busy")
	if r.code != jobs.ExitBusy || r.stderr != "job 'busy' is already running\n" {
		t.Fatal(r)
	}
	if _, err := os.Stat(filepath.Join(home, "jobs_runs.jsonl")); !os.IsNotExist(err) {
		t.Fatal("nothing ran")
	}
}

func TestHelpPrintsUsage(t *testing.T) {
	home := t.TempDir()
	for _, args := range [][]string{{"--help"}, {"list", "--help"}, {"--root", "/r", "run", "daily", "-h"}, {"help"}} {
		if r := zdxJobs(t, home, args...); r.code != 0 || !strings.Contains(r.stdout, "set-model NAME (SPEC | --clear)") {
			t.Errorf("%v: %+v", args, r)
		}
	}
}

func TestUsageErrors(t *testing.T) {
	home := t.TempDir()
	for _, args := range [][]string{{}, {"nope"}, {"--bogus", "list"}, {"list", "--bogus"}, {"run"}, {"run", "a", "--occurrence", "k"}, {"list", "--observe"}, {"list", "--scheduler", "--archived"}, {"set-model", "a"}, {"set-model", "a", "x", "--clear"}} {
		if r := zdxJobs(t, home, args...); r.code != 2 {
			t.Errorf("%v: %+v", args, r)
		}
	}
}

func jsonEqual(a, b any) bool {
	x, _ := json.Marshal(a)
	y, _ := json.Marshal(b)
	return bytes.Equal(x, y)
}

func TestListShowsEndAtAndAnExpiredWatch(t *testing.T) {
	home := t.TempDir()
	write(t, filepath.Join(home, "jobs", "watch.md"), "---\nschedule: \"*/15 * * * *\"\nend_at: \"2020-01-01T12:00:00Z\"\n---\nCheck.\n", 0o644)
	bin, _ := fakeResolve(t, `{"scheduler":null,"results":[{"settings":`+settings+`,"error":null}]}`)
	until := time.Date(2020, 1, 1, 12, 0, 0, 0, time.UTC).Local().Format("2006-01-02 15:04 -07:00")
	text := zdxJobs(t, home, "--zdx", bin, "list")
	if text.code != 0 || strings.TrimSpace(text.stdout) != "watch - */15 * * * * until "+until+" - expired" {
		t.Fatal(text)
	}
	r := zdxJobs(t, home, "--zdx", bin, "list", "--json")
	if !strings.Contains(r.stdout, `"end_at": "2020-01-01T12:00:00Z"`) || !strings.Contains(r.stdout, `"status": "expired"`) ||
		!strings.Contains(r.stdout, `"next_run_at": null`) {
		t.Fatal(r.stdout)
	}
}
