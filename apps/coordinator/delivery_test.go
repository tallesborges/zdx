//go:build unix

package coordinator

import (
	"context"
	"encoding/json"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/tallesborges/zdx/apps/shared/chat"
)

// updateCase answers a fake runner's coordinator_worker_update with the
// update text "[worker update] W".
const updateCase = `case " $* " in *" thread-op "*) IFS= read -r line; echo '{"reply":"text","text":"[worker update] W"}'; exit 0;; esac
`

// queuedUpdate is a worker result waiting on thread-1, kept as an input.
func queuedUpdate(t *testing.T, s *Server, f *fixture, id uint64, text string) *queued {
	t.Helper()
	turn := f.turn("/absent")
	turn.Text, turn.Profile = text, true
	turn, in, err := Accept(turn)
	if err != nil {
		t.Fatal(err)
	}
	return &queued{id: id, turn: turn, input: in, kind: "worker_update"}
}

// Worker results waiting directly behind each other run as one turn, as
// the engine service's drain batches them: their texts in arrival order,
// joined by blank lines, every input in turn_started, kept as one input
// while it runs and none once it is saved. A user message ends the batch
// and runs next, and the result behind it runs after it.
func TestServerBatchesWaitingWorkerResults(t *testing.T) {
	t.Parallel()
	f := newFixture(t)
	runner := f.runner(`cp "$(sed -n '/^--input$/{n;p;}' "$DIR/args")" "$DIR/input-$(date +%s%N).json"
` + echoRunner)
	s, c := served(t, f, runner, []string{"PATH=/usr/bin:/bin"})
	ctx := context.Background()
	sub, err := c.Subscribe(ctx, "thread-1")
	if err != nil {
		t.Fatal(err)
	}
	user := f.turn("/absent")
	user.Runner, user.Text, user.Client = s.Runner, "hello", "chat"
	user, userIn, err := Accept(user)
	if err != nil {
		t.Fatal(err)
	}
	s.mu.Lock()
	q := []*queued{
		queuedUpdate(t, s, f, 101, "UPDATE-ONE"),
		queuedUpdate(t, s, f, 102, "UPDATE-TWO"),
		queuedUpdate(t, s, f, 103, "UPDATE-THREE"),
		{id: 104, turn: user, input: userIn, kind: "user"},
		queuedUpdate(t, s, f, 105, "UPDATE-FOUR"),
	}
	for _, x := range q {
		x.turn.Runner = s.Runner
		x.turn.Env = []string{"PATH=/usr/bin:/bin"}
	}
	s.threads["thread-1"] = &threadState{queue: q}
	s.mu.Unlock()
	go s.drainThread(s.ctx, "thread-1")
	events := collect(t, sub, 3)
	var started [][]uint64
	for _, ev := range events {
		if ev.Type == chat.EventTurnStarted {
			var ids []uint64
			for _, in := range ev.Inputs {
				ids = append(ids, in.InputID)
			}
			started = append(started, ids)
		}
	}
	if got, _ := json.Marshal(started); string(got) != "[[101,102,103],[104],[105]]" {
		t.Fatalf("turns and their inputs: %s", got)
	}
	// (The fake runner's echo turns the text's escaped newlines into lines.)
	if log := f.read("log"); log != "start UPDATE-ONE\n\nUPDATE-TWO\n\nUPDATE-THREE\nend UPDATE-ONE\n\nUPDATE-TWO\n\nUPDATE-THREE\nstart hello\nend hello\nstart UPDATE-FOUR\nend UPDATE-FOUR\n" {
		t.Fatalf("turns in order, the batch's texts joined: %q", log)
	}
	if inputs, _ := Inputs(f.home); len(inputs) != 0 {
		t.Fatalf("every saved turn's input is gone: %+v", inputs)
	}
}

// With update_delivery = "steer", a worker result that arrives while its
// orchestrator's turn runs and takes steers joins that turn: one line in
// the steer file with source worker_update and the result's input id, as
// the engine service's steer inbox has it (a user's has source user). Not
// read by the end of the turn, it runs as the next turn; after a cancel it
// still runs (a result is never lost); after a cancel that clears the queue
// it is dropped. A result that arrives once the turn took no more steers
// (it reported its outcome) is queued.
func TestServerSteersAWorkerResultIntoTheRunningTurn(t *testing.T) {
	t.Parallel()
	for _, c := range []struct {
		name, end, want string
	}{
		{"unread", "release", "start one\nend one\nstart [worker update] W\nend [worker update] W\n"},
		{"cancelled", "cancel", "start one\ninterrupted one\nstart [worker update] W\nend [worker update] W\n"},
		{"cleared", "clear", "start one\ninterrupted one\n"},
		{"late", "late", "start one\nend one\nstart [worker update] W\nend [worker update] W\n"},
	} {
		t.Run(c.name, func(t *testing.T) {
			f := newFixture(t)
			if err := os.WriteFile(filepath.Join(f.dir, "update_delivery"), []byte("steer"), 0o600); err != nil {
				t.Fatal(err)
			}
			if err := os.WriteFile(filepath.Join(f.dir, "hold"), nil, 0o600); err != nil {
				t.Fatal(err)
			}
			s, cl := served(t, f, f.runner(updateCase+echoRunner), []string{"PATH=/usr/bin:/bin"})
			if s.updateDelivery != "steer" {
				t.Fatalf("update_delivery %q", s.updateDelivery)
			}
			ctx := context.Background()
			sub, err := cl.Subscribe(ctx, "thread-1")
			if err != nil {
				t.Fatal(err)
			}
			if _, err := cl.Submit(ctx, chat.SubmitRequest{ThreadID: "thread-1", Text: "one"}); err != nil {
				t.Fatal(err)
			}
			for i := 0; i < 200 && !strings.Contains(f.read("log"), "start one"); i++ {
				time.Sleep(20 * time.Millisecond)
			}
			if c.end == "late" {
				s.mu.Lock()
				s.threads["thread-1"].running.steerOpen = false
				s.mu.Unlock()
			}
			s.mu.Lock()
			s.workers.updating["thread-1"]++
			s.mu.Unlock()
			s.queueWorkerUpdate(&worker{id: "w-1"}, "thread-1", json.RawMessage(`{"kind":"completed"}`), false)
			s.mu.Lock()
			r := s.threads["thread-1"].running
			steerPath, steered, queued := r.steerPath, len(r.steers), len(s.threads["thread-1"].queue)
			s.mu.Unlock()
			if c.end == "late" {
				if steered != 0 || queued != 1 {
					t.Fatalf("a late result is queued: %d steered, %d queued", steered, queued)
				}
			} else {
				data, _ := os.ReadFile(steerPath)
				var line SteerLine
				if steered != 1 || queued != 0 || json.Unmarshal(data, &line) != nil || line.Source != "worker_update" || line.Text != "[worker update] W" || line.ID == "" {
					t.Fatalf("the result joins the turn: %d steered, %d queued, steer file %q", steered, queued, data)
				}
			}
			switch c.end {
			case "cancel":
				if err := cl.Cancel(ctx, "thread-1", false); err != nil {
					t.Fatal(err)
				}
			case "clear":
				if err := cl.Cancel(ctx, "thread-1", true); err != nil {
					t.Fatal(err)
				}
			}
			if err := os.WriteFile(filepath.Join(f.dir, "release"), nil, 0o600); err != nil {
				t.Fatal(err)
			}
			turns := 2
			if c.end == "clear" {
				turns = 1
			}
			events := collect(t, sub, turns)
			if got := f.read("log"); got != c.want {
				t.Fatalf("log %q, want %q", got, c.want)
			}
			dropped := 0
			for _, ev := range events {
				if ev.Type == chat.EventInputsDropped {
					dropped += len(ev.InputIDs)
				}
			}
			if (c.end == "clear") != (dropped == 1) {
				t.Fatalf("dropped %d", dropped)
			}
			for i := 0; i < 100; i++ {
				if inputs, _ := Inputs(f.home); len(inputs) == 0 {
					return
				}
				time.Sleep(20 * time.Millisecond)
			}
			inputs, _ := Inputs(f.home)
			t.Fatalf("nothing kept: %+v", inputs)
		})
	}
}

// A cancel naming any input of a batched turn stops that turn: the batch
// runs as one, under every one of its inputs.
func TestServerCancelsABatchByAnyOfItsInputs(t *testing.T) {
	t.Parallel()
	f := newFixture(t)
	if err := os.WriteFile(filepath.Join(f.dir, "hold"), nil, 0o600); err != nil {
		t.Fatal(err)
	}
	s, c := served(t, f, f.runner(echoRunner), []string{"PATH=/usr/bin:/bin"})
	ctx := context.Background()
	sub, err := c.Subscribe(ctx, "thread-1")
	if err != nil {
		t.Fatal(err)
	}
	s.mu.Lock()
	q := []*queued{queuedUpdate(t, s, f, 201, "UPDATE-ONE"), queuedUpdate(t, s, f, 202, "UPDATE-TWO")}
	for _, x := range q {
		x.turn.Runner, x.turn.Env = s.Runner, []string{"PATH=/usr/bin:/bin"}
	}
	s.threads["thread-1"] = &threadState{queue: q}
	s.mu.Unlock()
	go s.drainThread(s.ctx, "thread-1")
	for i := 0; i < 200 && !strings.Contains(f.read("log"), "start UPDATE-ONE"); i++ {
		time.Sleep(20 * time.Millisecond)
	}
	reply := raw(t, f.home, `{"op":"cancel","thread_id":"thread-1","input_id":202}`)
	if reply["cancelled_turn"] != true {
		t.Fatalf("%v", reply)
	}
	collect(t, sub, 1)
	if !strings.Contains(f.read("log"), "interrupted UPDATE-ONE") {
		t.Fatalf("the batch was interrupted: %q", f.read("log"))
	}
}
