//go:build unix

package coordinator

import (
	"context"
	"fmt"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"testing"
	"time"

	"github.com/tallesborges/zdx/apps/shared/chat"
)

// resetCase answers a fake runner's reset_thread line: it logs the line to
// $DIR/ops, waits while $DIR/resetwait exists and $DIR/resetgo does not,
// and answers ok, or Rust's lease conflict when $DIR/conflict exists. Any
// other line falls through to the rest of the script.
const resetCase = `case " $* " in *" thread-op "*)
IFS= read -r line
case "$line" in *'"op":"reset_thread"'*)
printf '%s\n' "$line" >> "$DIR/ops"
while [ -e "$DIR/resetwait" ] && [ ! -e "$DIR/resetgo" ]; do sleep 0.05; done
if [ -e "$DIR/conflict" ]; then echo '{"reply":"error","code":"conflict","message":"thread '\''thread-1'\'' has a turn running; cancel it first"}'
else echo '{"reply":"ok"}'; fi
exit 0;; esac;; esac
`

func (f *fixture) touch(name string) {
	f.t.Helper()
	if err := os.WriteFile(filepath.Join(f.dir, name), nil, 0o600); err != nil {
		f.t.Fatal(err)
	}
}

func keepInput(t *testing.T, home, thread, state string, owner int) string {
	t.Helper()
	id, _ := newID()
	stamp := now()
	if err := save(home, Input{ID: id, ThreadID: thread, Client: "service", Text: "old", State: state, Owner: owner, CreatedAt: stamp, UpdatedAt: stamp}); err != nil {
		t.Fatal(err)
	}
	return id
}

// statusThreads are the threads the server's status lists.
func statusThreads(t *testing.T, home string) []any {
	t.Helper()
	reply := raw(t, home, `{"op":"status"}`)
	report, _ := reply["report"].(map[string]any)
	threads, ok := report["threads"].([]any)
	if !ok {
		t.Fatalf("status %v", reply)
	}
	return threads
}

func keptIDs(t *testing.T, home string) map[string]bool {
	t.Helper()
	all, err := Inputs(home)
	if err != nil {
		t.Fatal(err)
	}
	out := map[string]bool{}
	for _, in := range all {
		out[in.ID] = true
	}
	return out
}

// An idle thread is reset by the runner (the line relayed as sent); the
// thread leaves the status, as the engine service drops its entry, and
// the inputs kept for its deleted history are dropped. A pending input of
// a live coordinator and another thread's input stay. A runner refusal
// (its lease conflict) is relayed and drops nothing; a request without a
// thread id is refused here.
func TestServerResetsAnIdleThreadAndDropsItsKeptInputs(t *testing.T) {
	t.Parallel()
	f := newFixture(t)
	_, c := served(t, f, f.runner(resetCase+echoRunner), []string{"PATH=/usr/bin:/bin"})
	ctx := context.Background()
	if err := c.Require(ctx, "reset_thread"); err != nil {
		t.Fatal(err)
	}
	sub, err := c.Subscribe(ctx, "thread-1")
	if err != nil {
		t.Fatal(err)
	}
	if _, err := c.Submit(ctx, chat.SubmitRequest{ThreadID: "thread-1", Text: "one"}); err != nil {
		t.Fatal(err)
	}
	collect(t, sub, 1)
	if st := statusThreads(t, f.home); len(st) != 1 {
		t.Fatalf("status before the reset: %v", st)
	}
	stale := []string{keepInput(t, f.home, "thread-1", StateNotStarted, 0), keepInput(t, f.home, "thread-1", StateAmbiguous, 0),
		keepInput(t, f.home, "thread-1", StateRecorded, 0), keepInput(t, f.home, "thread-1", StatePending, 0)}
	live := keepInput(t, f.home, "thread-1", StatePending, os.Getpid())
	other := keepInput(t, f.home, "thread-2", StateNotStarted, 0)

	line := `{"op":"reset_thread","thread_id":"thread-1"}`
	if reply := raw(t, f.home, line); reply["reply"] != "ok" {
		t.Fatalf("reset: %v", reply)
	}
	if got := f.read("ops"); got != line+"\n" {
		t.Fatalf("the runner got %q", got)
	}
	if st := statusThreads(t, f.home); len(st) != 0 {
		t.Fatalf("status after the reset: %v", st)
	}
	kept := keptIDs(t, f.home)
	for _, id := range stale {
		if kept[id] {
			t.Fatalf("input %s of the deleted history is kept", id)
		}
	}
	if !kept[live] || !kept[other] || len(kept) != 2 {
		t.Fatalf("kept %v, want %s and %s", kept, live, other)
	}

	f.touch("conflict")
	again := keepInput(t, f.home, "thread-1", StateNotStarted, 0)
	reply := raw(t, f.home, line)
	if reply["reply"] != "error" || reply["code"] != "conflict" || !strings.Contains(reply["message"].(string), "has a turn running") {
		t.Fatalf("the runner's refusal: %v", reply)
	}
	if !keptIDs(t, f.home)[again] {
		t.Fatal("a refused reset dropped a kept input")
	}
	if st := statusThreads(t, f.home); len(st) != 0 {
		t.Fatalf("a refused reset left a thread entry: %v", st)
	}
	if reply := raw(t, f.home, `{"op":"reset_thread"}`); reply["code"] != "invalid" || !strings.Contains(reply["message"].(string), "thread_id") {
		t.Fatalf("%v", reply)
	}
}

// While the thread has a turn running here, a reset is refused with the
// engine service's conflict, and the runner is never asked.
func TestServerRefusesAResetWhileTheThreadHasWork(t *testing.T) {
	t.Parallel()
	f := newFixture(t)
	f.touch("hold")
	_, c := served(t, f, f.runner(resetCase+echoRunner), []string{"PATH=/usr/bin:/bin"})
	ctx := context.Background()
	sub, err := c.Subscribe(ctx, "thread-1")
	if err != nil {
		t.Fatal(err)
	}
	if _, err := c.Submit(ctx, chat.SubmitRequest{ThreadID: "thread-1", Text: "one"}); err != nil {
		t.Fatal(err)
	}
	for !strings.Contains(f.read("log"), "start one") {
		time.Sleep(20 * time.Millisecond)
	}
	reply := raw(t, f.home, `{"op":"reset_thread","thread_id":"thread-1"}`)
	if reply["code"] != "conflict" || reply["message"] != "thread 'thread-1' has work queued or running; cancel it first" {
		t.Fatalf("%v", reply)
	}
	if f.exists("ops") {
		t.Fatal("the runner was asked to reset a running thread")
	}
	f.touch("release")
	collect(t, sub, 1)
}

// A message submitted while a reset runs waits in the queue: its turn
// starts only after the history is gone, and its kept input is not
// dropped with the old ones.
func TestServerRunsASubmitMadeDuringAResetAfterIt(t *testing.T) {
	t.Parallel()
	f := newFixture(t)
	f.touch("resetwait")
	_, c := served(t, f, f.runner(resetCase+echoRunner), []string{"PATH=/usr/bin:/bin"})
	ctx := context.Background()
	sub, err := c.Subscribe(ctx, "thread-1")
	if err != nil {
		t.Fatal(err)
	}
	done := make(chan map[string]any, 1)
	go func() { done <- raw(t, f.home, `{"op":"reset_thread","thread_id":"thread-1"}`) }()
	for !f.exists("ops") {
		time.Sleep(20 * time.Millisecond)
	}
	if _, err := c.Submit(ctx, chat.SubmitRequest{ThreadID: "thread-1", Text: "two"}); err != nil {
		t.Fatal(err)
	}
	if reply := raw(t, f.home, `{"op":"reset_thread","thread_id":"thread-1"}`); reply["code"] != "conflict" {
		t.Fatalf("a second reset meanwhile: %v", reply)
	}
	time.Sleep(300 * time.Millisecond)
	if f.exists("log") {
		t.Fatalf("a turn started during the reset: %q", f.read("log"))
	}
	f.touch("resetgo")
	if reply := <-done; reply["reply"] != "ok" {
		t.Fatalf("reset: %v", reply)
	}
	got := shape(collect(t, sub, 1))
	if strings.Join(got, " ") != "turn_started agent:assistant_delta=two agent:turn_finished turn_ended" {
		t.Fatalf("events %v", got)
	}
	if log := f.read("log"); log != "start two\nend two\n" {
		t.Fatalf("log %q", log)
	}
}

// A runner that answers the worker check but not every operation this
// server relays (a build from before one) is refused before anything is
// served, naming what it lacks; so is one that cannot list them (a build
// from before the list). The server would report capabilities its runner
// refuses.
func TestServerRefusesARunnerWithoutItsOperations(t *testing.T) {
	t.Parallel()
	f := newFixture(t)
	fewer := slices.DeleteFunc(relayedOps(), func(op string) bool { return op == "generate" || op == "reset_thread" })
	for answer, why := range map[string]string{
		runnerOpsReply(fewer): "does not answer generate, reset_thread",
		`{"reply":"error","code":"invalid","message":"parse the request: unknown variant"}`: "does not list the operations it answers: parse the request",
	} {
		runner := f.script(`case " $* " in *" thread-op "*)
IFS= read -r req
case "$req" in *coordinator_worker_mirrors*) echo '{"reply":"worker_mirrors","mirrors":[]}'; exit 0;; esac
echo '` + answer + `'; exit 0;; esac
exit 9
`)
		s := &Server{Home: f.home, Runner: runner, Root: f.root}
		err := s.Prepare(context.Background())
		if err == nil || !strings.Contains(err.Error(), "cannot answer this coordinator's operations") || !strings.Contains(err.Error(), why) {
			t.Fatalf("Prepare: %v, want %q", err, why)
		}
		if _, err := os.Stat(filepath.Join(f.home, "run", "engine.pid")); !os.IsNotExist(err) {
			t.Fatalf("a refused runner took the home: %v", err)
		}
	}
}

// Making a thread a persistent profile is the engine service's check
// here: refused with its conflict once the thread's last submit was an
// ordinary one (the runner is not asked); a thread with nothing here is
// relayed with the worker exec contract, so a runner that cannot run
// profile turns refuses it. A metadata change without a profile is relayed
// as before.
func TestServerChecksAProfileUpdate(t *testing.T) {
	t.Parallel()
	f := newFixture(t)
	updateCase := `case " $* " in *" thread-op "*)
IFS= read -r line
case "$line" in *'"op":"update_thread"'*)
printf '%s | %s\n' "$*" "$line" >> "$DIR/ops"
echo '{"reply":"thread_updated","thread_id":"x"}'; exit 0;; esac;; esac
`
	_, c := served(t, f, f.runner(updateCase+echoRunner), []string{"PATH=/usr/bin:/bin"})
	ctx := context.Background()
	sub, err := c.Subscribe(ctx, "thread-1")
	if err != nil {
		t.Fatal(err)
	}
	if _, err := c.Submit(ctx, chat.SubmitRequest{ThreadID: "thread-1", Text: "one"}); err != nil {
		t.Fatal(err)
	}
	collect(t, sub, 1)
	reply := raw(t, f.home, `{"op":"update_thread","thread_id":"thread-1","persistent_profile":"orchestrator"}`)
	if reply["code"] != "conflict" || reply["message"] != "thread 'thread-1' runs here as an ordinary thread; it cannot take a profile" {
		t.Fatalf("%v", reply)
	}
	if f.exists("ops") {
		t.Fatalf("the runner was asked: %q", f.read("ops"))
	}
	if reply := raw(t, f.home, `{"op":"update_thread","thread_id":"thread-2","persistent_profile":"orchestrator"}`); reply["reply"] != "thread_updated" {
		t.Fatalf("%v", reply)
	}
	if got := f.read("ops"); !strings.Contains(got, fmt.Sprintf("thread-op --protocol 2 --worker-exec %d |", WorkerExec)) || !strings.Contains(got, `"thread_id":"thread-2"`) {
		t.Fatalf("the runner got %q", got)
	}
	if reply := raw(t, f.home, `{"op":"update_thread","thread_id":"thread-1","title":"x"}`); reply["reply"] != "thread_updated" {
		t.Fatalf("%v", reply)
	}
	if st := statusThreads(t, f.home); len(st) != 1 {
		t.Fatalf("a profile update left a thread entry: %v", st)
	}
}
