//go:build unix

package coordinator

import (
	"context"
	"encoding/json"
	"errors"
	"net"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/tallesborges/zdx/apps/shared/chat"
	"github.com/tallesborges/zdx/apps/shared/protocol"
	"github.com/tallesborges/zdx/apps/shared/socket"
)

// served starts a Server on f's home with runner; the chat client is the
// one the chat TUI uses. It stops at the end of the test.
func served(t *testing.T, f *fixture, runner string, env []string) (*Server, *chat.Client) {
	t.Helper()
	s, c, _ := startServer(t, f, runner, env)
	return s, c
}

// startServer is served with an explicit stop (idempotent; also run at
// the end of the test). The views root is f.root.
func startServer(t *testing.T, f *fixture, runner string, env []string) (*Server, *chat.Client, func()) {
	t.Helper()
	s := &Server{Home: f.home, Runner: runner, Root: f.root, Env: env, HelloTimeout: 30 * time.Second, CancelGrace: 3 * time.Second}
	// As `serve` does: the runner is pinned and checked first.
	if err := s.Prepare(context.Background()); err != nil {
		t.Fatal(err)
	}
	ln, stop, err := s.Listen()
	if err != nil {
		t.Fatal(err)
	}
	ctx, cancel := context.WithCancel(context.Background())
	done := make(chan error, 1)
	go func() { done <- s.Serve(ctx, ln) }()
	var once sync.Once
	end := func() {
		once.Do(func() {
			cancel()
			if err := <-done; err != nil {
				t.Errorf("serve: %v", err)
			}
			stop()
		})
	}
	t.Cleanup(end)
	return s, chat.New(f.home, f.root), end
}

// raw sends one request line and returns the first reply line.
func raw(t *testing.T, home, line string) map[string]any {
	t.Helper()
	conn, err := net.Dial("unix", protocol.SocketPath(home))
	if err != nil {
		t.Fatal(err)
	}
	defer conn.Close()
	if _, err := conn.Write([]byte(line + "\n")); err != nil {
		t.Fatal(err)
	}
	_ = conn.SetReadDeadline(time.Now().Add(10 * time.Second))
	buf := make([]byte, 64<<10)
	n, _ := conn.Read(buf)
	var reply map[string]any
	if err := json.Unmarshal([]byte(strings.SplitN(string(buf[:n]), "\n", 2)[0]), &reply); err != nil {
		t.Fatalf("reply %q: %v", buf[:n], err)
	}
	return reply
}

// collect reads sub's events until n turn_ended events arrived.
func collect(t *testing.T, sub *chat.Subscription, ended int) []chat.Event {
	t.Helper()
	var out []chat.Event
	timeout := time.After(30 * time.Second)
	for ended > 0 {
		select {
		case ev, ok := <-sub.Events:
			if !ok {
				t.Fatalf("the subscription closed: %v (%d events)", sub.Err(), len(out))
			}
			out = append(out, ev)
			if ev.Type == chat.EventTurnEnded {
				ended--
			}
		case <-timeout:
			t.Fatalf("timed out; events so far: %+v", out)
		}
	}
	return out
}

// shape is the events as type (and agent type) with their turn id.
func shape(events []chat.Event) []string {
	var out []string
	for _, ev := range events {
		s := ev.Type
		if ev.Type == chat.EventAgent {
			a, _ := ev.Agent()
			s += ":" + a.Type
			if a.Type == "assistant_delta" {
				s += "=" + a.Text
			}
		}
		out = append(out, s)
	}
	return out
}

// echoRunner is a fake runner: it logs `start <text>` and `end <text>` to
// $DIR/log around a pause, streams one delta with the message, and ends the
// turn saved. A SIGINT ends it interrupted and saved.
const echoRunner = helloAndGo + `input=$(sed -n '/^--input$/{n;p;}' "$DIR/args")
text=$(sed 's/.*"text":"\([^"]*\)".*/\1/' "$input")
echo "start $text" >> "$DIR/log"
trap 'printf "%s\n" "{\"event\":{\"type\":\"turn_finished\",\"status\":{\"status\":\"interrupted\"},\"final_text\":\"\",\"messages\":[],\"prior_message_count\":0}}" "\"persisted\""; echo "interrupted $text" >> "$DIR/log"; exit 0' INT
i=0; while [ $i -lt 5 ] && [ ! -e "$DIR/hold" -o -e "$DIR/release" ]; do sleep 0.05; i=$((i+1)); done
while [ -e "$DIR/hold" ] && [ ! -e "$DIR/release" ]; do sleep 0.05; done
printf '%s\n' "{\"event\":{\"type\":\"assistant_delta\",\"text\":\"$text\"}}"
echo "end $text" >> "$DIR/log"
printf '%s\n' "{\"event\":{\"type\":\"turn_finished\",\"status\":{\"status\":\"completed\"},\"final_text\":\"$text\",\"messages\":[],\"prior_message_count\":0}}"
exec 3>&-
printf '%s\n' '"persisted"'
`

// The chat client's round trip: two messages submitted back to back run as
// two turns of one thread, one after the other (the second waits behind the
// first), and the subscription gets each turn's events in order.
func TestServerRunsTwoTurnsInOrder(t *testing.T) {
	t.Parallel()
	f := newFixture(t)
	_, c := served(t, f, f.runner(echoRunner), []string{"PATH=/usr/bin:/bin"})
	ctx := context.Background()
	if err := c.Require(ctx, "ordinary_submit", "chat_submit", "subscribe_thread"); err != nil {
		t.Fatal(err)
	}
	sub, err := c.Subscribe(ctx, "thread-1")
	if err != nil {
		t.Fatal(err)
	}
	first, err := c.Submit(ctx, chat.SubmitRequest{ThreadID: "thread-1", Text: "one"})
	if err != nil {
		t.Fatal(err)
	}
	second, err := c.Submit(ctx, chat.SubmitRequest{ThreadID: "thread-1", Text: "two"})
	if err != nil || second.QueuedAhead != 1 || second.InTurn || second.InputID <= first.InputID {
		t.Fatalf("second submit %+v %v (first %+v)", second, err, first)
	}
	got := shape(collect(t, sub, 2))
	want := []string{
		"turn_started", "agent:assistant_delta=one", "agent:turn_finished", "turn_ended",
		"turn_started", "agent:assistant_delta=two", "agent:turn_finished", "turn_ended",
	}
	if strings.Join(got, " ") != strings.Join(want, " ") {
		t.Fatalf("events\n got %v\nwant %v", got, want)
	}
	if log := f.read("log"); log != "start one\nend one\nstart two\nend two\n" {
		t.Fatalf("the turns overlapped: %q", log)
	}
	if turn, err := c.RunningTurn(ctx, "thread-1"); err != nil || turn != 0 {
		t.Fatalf("running turn %d %v", turn, err)
	}
	if inputs, _ := Inputs(f.home); len(inputs) != 0 {
		t.Fatalf("kept %+v", inputs)
	}
}

// A follow=turn submit streams its own turn on its connection and closes.
func TestServerFollowedSubmitStreamsItsTurn(t *testing.T) {
	t.Parallel()
	f := newFixture(t)
	served(t, f, f.runner(echoRunner), []string{"PATH=/usr/bin:/bin"})
	conn, err := net.Dial("unix", protocol.SocketPath(f.home))
	if err != nil {
		t.Fatal(err)
	}
	defer conn.Close()
	req, _ := json.Marshal(map[string]any{"op": "submit", "thread_id": "thread-1", "root": f.root, "ordinary": true, "chat": true,
		"text": "followed", "images": []any{}, "follow": "turn", "delivery": "queue"})
	conn.Write(append(req, '\n'))
	_ = conn.SetReadDeadline(time.Now().Add(20 * time.Second))
	dec := json.NewDecoder(conn)
	var kinds []string
	for {
		var line map[string]any
		if err := dec.Decode(&line); err != nil {
			break
		}
		kind, _ := line["reply"].(string)
		if ev, ok := line["event"].(map[string]any); ok {
			kind += ":" + ev["type"].(string)
		}
		kinds = append(kinds, kind)
	}
	want := "submitted event:turn_started event:agent event:agent event:turn_ended"
	if strings.Join(kinds, " ") != want {
		t.Fatalf("got %v", kinds)
	}
}

// One thread waits with at most MaxQueued inputs; the next submit is
// refused with busy and keeps nothing. Cancel with clear_queue interrupts
// the running turn (its runner saves it) and drops the waiting inputs.
func TestServerBoundsTheQueueAndCancels(t *testing.T) {
	t.Parallel()
	f := newFixture(t)
	if err := os.WriteFile(filepath.Join(f.dir, "hold"), nil, 0o600); err != nil {
		t.Fatal(err)
	}
	_, c := served(t, f, f.runner(echoRunner), []string{"PATH=/usr/bin:/bin"})
	ctx := context.Background()
	sub, err := c.Subscribe(ctx, "thread-1")
	if err != nil {
		t.Fatal(err)
	}
	if _, err := c.Submit(ctx, chat.SubmitRequest{ThreadID: "thread-1", Text: "running"}); err != nil {
		t.Fatal(err)
	}
	for !strings.Contains(f.read("log"), "start running") {
		time.Sleep(20 * time.Millisecond)
	}
	for i := 0; i < MaxQueued; i++ {
		if _, err := c.Submit(ctx, chat.SubmitRequest{ThreadID: "thread-1", Text: "waiting"}); err != nil {
			t.Fatalf("submit %d: %v", i, err)
		}
	}
	_, err = c.Submit(ctx, chat.SubmitRequest{ThreadID: "thread-1", Text: "too many"})
	var se *protocol.ServiceError
	if !errors.As(err, &se) || se.Code != "busy" {
		t.Fatalf("a submit past the bound: %v", err)
	}
	if inputs, _ := Inputs(f.home); len(inputs) != 1+MaxQueued {
		t.Fatalf("kept %d inputs", len(inputs))
	}
	if err := c.Cancel(ctx, "thread-1", true); err != nil {
		t.Fatal(err)
	}
	events := collect(t, sub, 1)
	var dropped int
	var status string
	for _, ev := range events {
		if ev.Type == chat.EventInputsDropped {
			dropped += len(ev.InputIDs)
		}
		if a, _ := ev.Agent(); a.Type == "turn_finished" {
			status = a.Status.Status
		}
	}
	if dropped != MaxQueued || status != "interrupted" {
		t.Fatalf("dropped %d, status %q: %v", dropped, status, shape(events))
	}
	if !strings.Contains(f.read("log"), "interrupted running") || strings.Count(f.read("log"), "start") != 1 {
		t.Fatalf("log %q", f.read("log"))
	}
	if inputs, _ := Inputs(f.home); len(inputs) != 0 {
		t.Fatalf("kept %+v", inputs)
	}
}

// What this slice does not serve is refused with a reason, and the chat
// client sees the missing capabilities before it sends anything.
func TestServerRefusesWhatItDoesNotServe(t *testing.T) {
	t.Parallel()
	f := newFixture(t)
	_, c := served(t, f, f.runner(echoRunner), []string{"PATH=/usr/bin:/bin"})
	var unsupported *protocol.ErrUnsupported
	if err := c.Require(context.Background(), chat.Required...); err != nil {
		t.Fatalf("the chat TUI's set: %v", err)
	}
	for _, capability := range []string{"no_such_capability"} {
		if err := c.Require(context.Background(), capability); !errors.As(err, &unsupported) {
			t.Fatalf("%s is reported: %v", capability, err)
		}
	}
	submit := func(extra string) string {
		return `{"op":"submit","thread_id":"thread-1","root":"` + f.root + `","ordinary":true,"chat":true,"text":"x","images":[],"follow":"none","delivery":"queue"` + extra + `}`
	}
	for line, why := range map[string]string{
		`{"op":"release","thread_id":"thread-1","turn_id":1}`:       "`holder` token",
		`{"op":"no_such_view","thread_id":"thread-1"}`:              `does not serve "no_such_view"`,
		`{"op":"record_delivery","thread_id":"thread-1"}`:           "needs a thread_id and a record",
		`{"op":"subscribe","renderer":true,"thread_id":"thread-1"}`: "applies only to observers",
		`not json`:                                      "not a JSON object",
		submit(`,"route":{"chat":-1,"topic":2}`):        "without a route",
		submit(`,"zdit":true`):                          "chat or zdit, not both",
		submit(`,"images":[{"mime_type":"image/png"}]`): "image 1 needs a mime_type and data",
		submit(`,"images":[{"mime_type":"image/png","data":"AA=="},{}]`): "image 2 needs",
		strings.Replace(submit(""), `"text":"x"`, `"text":" "`, 1):       "message is empty",
		submit(`,"rerun":true`):                                                        "send no text",
		submit(`,"rerun":true,"text":"","model":"anthropic:x"`):                        "--model applies only when a thread is created",
		submit(`,"follow":"all"`):                                                      "follow all",
		strings.Replace(submit(""), `"ordinary":true`, `"ordinary":false`, 1):          "apply only to an ordinary thread",
		strings.Replace(submit(""), `"thread_id":"thread-1"`, `"thread_id":"../x"`, 1): "invalid thread id",
	} {
		reply := raw(t, f.home, line)
		if reply["reply"] != "error" || !strings.Contains(reply["message"].(string), why) {
			t.Errorf("%s: %v", line, reply)
		}
	}
	if inputs, _ := Inputs(f.home); len(inputs) != 0 {
		t.Fatalf("a refused submit kept %+v", inputs)
	}
	if f.exists("args") {
		t.Fatal("a refused submit started a runner")
	}
}

// A zdit submit (capability zdit_submit) runs as the zdit client: the
// runner's input names it, so the runner picks the zdit layer and surface.
func TestServerRunsAZditSubmitAsTheZditClient(t *testing.T) {
	t.Parallel()
	f := newFixture(t)
	runner := f.runner(`cp "$(sed -n '/^--input$/{n;p;}' "$DIR/args")" "$DIR/input.json"
` + echoRunner)
	_, c := served(t, f, runner, []string{"PATH=/usr/bin:/bin"})
	ctx := context.Background()
	if err := c.Require(ctx, "ordinary_submit", "zdit_submit"); err != nil {
		t.Fatal(err)
	}
	sub, err := c.Subscribe(ctx, "thread-1")
	if err != nil {
		t.Fatal(err)
	}
	line := `{"op":"submit","thread_id":"thread-1","root":"` + f.root + `","ordinary":true,"zdit":true,"text":"hello","images":[],"follow":"none","delivery":"queue"}`
	if reply := raw(t, f.home, line); reply["reply"] != "submitted" {
		t.Fatalf("submit: %v", reply)
	}
	collect(t, sub, 1)
	if got := f.read("input.json"); !strings.Contains(got, `"client":"zdit"`) {
		t.Fatalf("the runner gets the zdit client: %s", got)
	}
}

// A runner that never starts the turn ends it failed on the stream, with
// the message kept (not started) and named: here the server's pinned
// runner file is gone (a generation deleted while the server ran).
func TestServerReportsATurnThatDidNotStart(t *testing.T) {
	t.Parallel()
	f := newFixture(t)
	runner := f.runner(echoRunner)
	_, c := served(t, f, runner, nil)
	if err := os.Remove(runner); err != nil {
		t.Fatal(err)
	}
	ctx := context.Background()
	sub, err := c.Subscribe(ctx, "thread-1")
	if err != nil {
		t.Fatal(err)
	}
	if _, err := c.Submit(ctx, chat.SubmitRequest{ThreadID: "thread-1", Text: "hello"}); err != nil {
		t.Fatal(err)
	}
	events := collect(t, sub, 1)
	a, _ := events[len(events)-2].Agent()
	in := f.kept(StateNotStarted)
	if a.Type != "turn_finished" || a.Status.Status != "failed" || !strings.Contains(a.Status.Message, in.ID) {
		t.Fatalf("%v %+v %+v", shape(events), *a.Status, in)
	}
}

// The server refuses to start on a home with an engine service, takes
// run/engine.pid while it runs (so an older build's engine refuses), and a
// second server on the same home is refused.
func TestServerDoesNotShareAHome(t *testing.T) {
	t.Parallel()
	f := newFixture(t)
	run := filepath.Join(f.home, "run")
	os.MkdirAll(run, 0o700)
	os.WriteFile(filepath.Join(run, "engine.pid"), []byte(itoa(os.Getppid())), 0o600)
	if _, _, err := (&Server{Home: f.home}).Listen(); err == nil || !strings.Contains(err.Error(), "engine service runs") {
		t.Fatalf("a live engine.pid: %v", err)
	}
	os.Remove(filepath.Join(run, "engine.pid"))
	served(t, f, f.runner(echoRunner), nil)
	if pid, _ := os.ReadFile(filepath.Join(run, "engine.pid")); string(pid) != itoa(os.Getpid()) {
		t.Fatalf("engine.pid %q", pid)
	}
	if _, _, err := (&Server{Home: f.home}).Listen(); err == nil {
		t.Fatal("a second server started")
	}
	if _, err := socket.NewClient(protocol.SocketPath(f.home)).Status(context.Background(), nil); err != nil {
		t.Fatal(err)
	}
}

func itoa(n int) string { return strconv.Itoa(n) }

// catalog and update_thread are the runner's answers, relayed as it
// printed them; a runner that cannot answer gets an internal error, never a
// made-up reply.
func TestServerRelaysTheRunnersThreadOps(t *testing.T) {
	t.Parallel()
	f := newFixture(t)
	runner := f.script(mirrorsCase + `case " $* " in *" thread-op "*) ;; *) exit 9;; esac
printf '%s\n' "$@" > "$DIR/args"
IFS= read -r line
printf '%s' "$line" > "$DIR/op"
printf '%s\n' '{"reply":"catalog","body":{"from":"runner"}}'
`)
	served(t, f, runner, nil)
	reply := raw(t, f.home, `{"op":"catalog","kind":"picker","root":"/r"}`)
	if body, _ := reply["body"].(map[string]any); reply["reply"] != "catalog" || body["from"] != "runner" {
		t.Fatalf("%v", reply)
	}
	// The catalog gets this server's live workers too (none here), keys in
	// order.
	if f.read("op") != `{"kind":"picker","op":"catalog","root":"/r","workers":[]}` {
		t.Fatalf("the runner got %q", f.read("op"))
	}
	for _, op := range []string{"threads_list", "thread_view", "thread_trajectory", "thread_workers", "thread_context", "thread_root",
		"btw_seed", "topic_start", "set_chat_model", "generate"} {
		line := `{"op":"` + op + `","thread_id":"thread-1"}`
		// The views with live workers get this server's (none here).
		want := line
		if liveWorkerViews[op] {
			want = `{"op":"` + op + `","thread_id":"thread-1","workers":[]}`
		}
		if reply := raw(t, f.home, line); reply["reply"] != "catalog" || f.read("op") != want {
			t.Fatalf("%s: %v (runner got %q)", op, reply, f.read("op"))
		}
	}
	if !strings.Contains(f.read("args"), "--root\n"+f.root+"\nengine\nthread-op") {
		t.Fatalf("the runner's views root: %q", f.read("args"))
	}
	f.script("echo 'unrecognized subcommand' >&2\nexit 2\n")
	reply = raw(t, f.home, `{"op":"update_thread","thread_id":"thread-1","title":"x"}`)
	if reply["reply"] != "error" || reply["code"] != "internal" || !strings.Contains(reply["message"].(string), "unrecognized subcommand") {
		t.Fatalf("%v", reply)
	}
	f.script("echo not-json\n")
	if reply = raw(t, f.home, `{"op":"catalog","kind":"picker"}`); reply["reply"] != "error" || !strings.Contains(reply["message"].(string), "cannot be read") {
		t.Fatalf("%v", reply)
	}
}

// A saved turn whose runner still waits for its background commands does
// not hold the thread: the next turn starts while it waits (it closed its
// lease before "persisted"). Stopping the server stops it.
func TestServerDoesNotWaitForABackgroundDrain(t *testing.T) {
	t.Parallel()
	f := newFixture(t)
	runner := f.runner(helloAndGo + `printf '%s\n' '` + finishedLine + `' '"persisted"'
exec 3>&-
echo "saved $$" >> "$DIR/log"
if [ ! -e "$DIR/drained" ]; then touch "$DIR/drained"; sleep 30; echo "drain ended" >> "$DIR/log"; fi
`)
	s, c := served(t, f, runner, []string{"PATH=/usr/bin:/bin"})
	ctx := context.Background()
	sub, err := c.Subscribe(ctx, "thread-1")
	if err != nil {
		t.Fatal(err)
	}
	start := time.Now()
	for _, text := range []string{"one", "two"} {
		if _, err := c.Submit(ctx, chat.SubmitRequest{ThreadID: "thread-1", Text: text}); err != nil {
			t.Fatal(err)
		}
	}
	collect(t, sub, 2)
	if elapsed := time.Since(start); elapsed > 15*time.Second {
		t.Fatalf("the second turn waited for the first runner's drain (%v)", elapsed)
	}
	// Each runner logs "saved" after its "persisted" line, so the second
	// one may log it after its turn has ended here.
	for deadline := time.Now().Add(5 * time.Second); strings.Count(f.read("log"), "saved") < 2 && time.Now().Before(deadline); {
		time.Sleep(10 * time.Millisecond)
	}
	if strings.Count(f.read("log"), "saved") != 2 || strings.Contains(f.read("log"), "drain ended") {
		t.Fatalf("log %q", f.read("log"))
	}
	// The second runner exits right after its turn; the first one drains.
	draining := 0
	for deadline := time.Now().Add(5 * time.Second); ; time.Sleep(20 * time.Millisecond) {
		s.mu.Lock()
		draining = len(s.draining)
		s.mu.Unlock()
		if draining == 1 || time.Now().After(deadline) {
			break
		}
	}
	if draining != 1 {
		t.Fatalf("%d runners draining", draining)
	}
}

// A rerun (Try again) runs the thread's kept input, never anything else: a
// message the runner never got is sent again as a new message, and a
// thread with an input whose outcome is unknown refuses it and starts no
// runner. With nothing kept the runner is asked for the saved history
// (historyRerun); this fake cannot answer, so nothing runs or is kept.
func TestServerRerunRunsOnlyTheKeptInput(t *testing.T) {
	t.Parallel()
	f := newFixture(t)
	runner := f.runner(`printf '%s\n' '{"refused":{"reason":"not today"}}'` + "\n")
	_, c := served(t, f, runner, []string{"PATH=/usr/bin:/bin"})
	ctx := context.Background()
	if _, err := c.Submit(ctx, chat.SubmitRequest{ThreadID: "thread-1", Rerun: true}); err == nil || !strings.Contains(err.Error(), "cannot be read") {
		t.Fatalf("nothing kept: %v", err)
	}
	if inputs, _ := Inputs(f.home); len(inputs) != 0 {
		t.Fatalf("a refused rerun kept %+v", inputs)
	}
	sub, err := c.Subscribe(ctx, "thread-1")
	if err != nil {
		t.Fatal(err)
	}
	if _, err := c.Submit(ctx, chat.SubmitRequest{ThreadID: "thread-1", Text: "hello"}); err != nil {
		t.Fatal(err)
	}
	collect(t, sub, 1)
	in := f.kept(StateNotStarted)

	f.runner(helloAndGo + `cp "$(sed -n '/^--input$/{n;p;}' "$DIR/args")" "$DIR/input.json"` + "\nprintf '%s\\n' '" + finishedLine + "' '\"persisted\"'\n")
	if _, err := c.Submit(ctx, chat.SubmitRequest{ThreadID: "thread-1", Rerun: true}); err != nil {
		t.Fatal(err)
	}
	collect(t, sub, 1)
	var input map[string]any
	if err := json.Unmarshal([]byte(f.read("input.json")), &input); err != nil || input["text"] != "hello" || input["rerun"] != false {
		t.Fatalf("a message never saved is sent as the new message it was: %v %v", input, err)
	}
	if _, err := LoadInput(f.home, in.ID); err == nil {
		t.Fatal("the saved input is still kept")
	}

	ambiguous := Input{ID: "0000000000000000000000000000abcd", ThreadID: "thread-1", Root: f.root, Client: "chat", Text: "earlier",
		State: StateAmbiguous, Reason: "the thread does not say", Runner: runner, CreatedAt: now(), UpdatedAt: now()}
	if err := save(f.home, ambiguous); err != nil {
		t.Fatal(err)
	}
	_ = os.Remove(filepath.Join(f.dir, "args"))
	if _, err := c.Submit(ctx, chat.SubmitRequest{ThreadID: "thread-1", Rerun: true}); err == nil || !strings.Contains(err.Error(), "outcome is unknown") {
		t.Fatalf("an ambiguous thread refuses the rerun: %v", err)
	}
	if f.exists("args") {
		t.Fatal("a refused rerun started a runner")
	}
	if kept, err := LoadInput(f.home, ambiguous.ID); err != nil || kept.State != StateAmbiguous {
		t.Fatalf("the ambiguous input stays as it was: %+v %v", kept, err)
	}
}

// A steer admitted into the running turn is kept as steered before its
// line reaches the runner: a coordinator that stops then cannot tell
// whether the runner added it, and Reconcile keeps it ambiguous instead of
// not_started (which would send it again). Unreported, it runs as the next
// turn, and nothing is kept once both turns are saved.
func TestServerKeepsAnAdmittedSteerSteered(t *testing.T) {
	t.Parallel()
	f := newFixture(t)
	if err := os.WriteFile(filepath.Join(f.dir, "hold"), nil, 0o600); err != nil {
		t.Fatal(err)
	}
	_, c := served(t, f, f.runner(echoRunner), []string{"PATH=/usr/bin:/bin"})
	ctx := context.Background()
	sub, err := c.Subscribe(ctx, "thread-1")
	if err != nil {
		t.Fatal(err)
	}
	if _, err := c.Submit(ctx, chat.SubmitRequest{ThreadID: "thread-1", Text: "one"}); err != nil {
		t.Fatal(err)
	}
	for i := 0; i < 200 && !strings.Contains(f.read("log"), "start one"); i++ {
		time.Sleep(20 * time.Millisecond)
	}
	steered, err := c.Submit(ctx, chat.SubmitRequest{ThreadID: "thread-1", Text: "two", Steer: true})
	if err != nil || !steered.InTurn {
		t.Fatalf("steer %+v %v", steered, err)
	}
	inputs, _ := Inputs(f.home)
	if len(inputs) != 2 || inputs[0].Steered || !inputs[1].Steered || inputs[1].Text != "two" || inputs[1].SinceLines != nil {
		t.Fatalf("kept %+v", inputs)
	}

	// The same record left behind by a stopped coordinator.
	other := newFixture(t)
	left := inputs[1]
	left.ID = "beef"
	if err := save(other.home, left); err != nil {
		t.Fatal(err)
	}
	out, err := Reconcile(ctx, Turn{Home: other.home, Runner: other.script("touch \"$DIR/ran\"\n")}, "beef")
	if err != nil || out.Result != Ambiguous || !strings.Contains(out.Reason, "sent into a running turn") || other.exists("ran") {
		t.Fatalf("%+v %v (runner ran: %v)", out, err, other.exists("ran"))
	}

	if err := os.WriteFile(filepath.Join(f.dir, "release"), nil, 0o600); err != nil {
		t.Fatal(err)
	}
	collect(t, sub, 2)
	if log := f.read("log"); log != "start one\nend one\nstart two\nend two\n" {
		t.Fatalf("log %q", log)
	}
	if inputs, _ := Inputs(f.home); len(inputs) != 0 {
		t.Fatalf("kept %+v", inputs)
	}
}

// Stopping the server with a rerun queued (Try again of a recorded input,
// its turn not started yet) leaves that input recorded: its message is
// saved, and not_started would send it again as a new message. A queued
// new message is kept not_started.
func TestServerStopKeepsAQueuedRerunRecorded(t *testing.T) {
	t.Parallel()
	f := newFixture(t)
	s, _, stop := startServer(t, f, f.runner(echoRunner), []string{"PATH=/usr/bin:/bin"})
	zero, stamp := 0, now()
	recorded := Input{ID: "rec1", ThreadID: "thread-r", Root: f.root, Client: "chat", Text: "hello", State: StateRecorded,
		Reason: "the turn failed", Runner: "/absent", Owner: os.Getpid(), SinceLines: &zero, CreatedAt: stamp, UpdatedAt: stamp}
	fresh := recorded
	fresh.ID, fresh.Text, fresh.State, fresh.Reason, fresh.SinceLines = "new1", "later", StatePending, "", nil
	for _, in := range []Input{recorded, fresh} {
		if err := save(f.home, in); err != nil {
			t.Fatal(err)
		}
	}
	rerun := f.turn("/absent")
	rerun.ThreadID, rerun.Rerun, rerun.Text = "thread-r", true, ""
	s.mu.Lock()
	// Draining: as if its drainer had not taken the queue yet.
	s.threads["thread-r"] = &threadState{draining: true, queue: []*queued{
		{id: 1, turn: rerun, input: recorded, kind: "user"},
		{id: 2, turn: f.turn("/absent"), input: fresh, kind: "user"},
	}}
	s.mu.Unlock()
	stop()
	if in, err := LoadInput(f.home, "rec1"); err != nil || in.State != StateRecorded || in.UpdatedAt != stamp {
		t.Fatalf("the queued rerun's input: %+v %v", in, err)
	}
	if in, err := LoadInput(f.home, "new1"); err != nil || in.State != StateNotStarted {
		t.Fatalf("the queued message: %+v %v", in, err)
	}
}

// A message with inline images: the runner's input carries them as the
// client sent them, and the kept input holds them, so a message that never
// ran is sent again whole (a retry of a not_started input). A steer with
// images waits in the queue, as the engine service queues one.
func TestServerSendsAMessagesImagesToTheRunner(t *testing.T) {
	t.Parallel()
	f := newFixture(t)
	if err := os.WriteFile(filepath.Join(f.dir, "hold"), nil, 0o600); err != nil {
		t.Fatal(err)
	}
	runner := f.runner(`cp "$(sed -n '/^--input$/{n;p;}' "$DIR/args")" "$DIR/input-$$.json"
` + echoRunner)
	_, c := served(t, f, runner, []string{"PATH=/usr/bin:/bin"})
	ctx := context.Background()
	sub, err := c.Subscribe(ctx, "thread-1")
	if err != nil {
		t.Fatal(err)
	}
	image := chat.Image{MimeType: "image/png", Data: "AAAA"}
	if _, err := c.Submit(ctx, chat.SubmitRequest{ThreadID: "thread-1", Text: "one", Images: []chat.Image{image}}); err != nil {
		t.Fatal(err)
	}
	for i := 0; i < 200 && !strings.Contains(f.read("log"), "start one"); i++ {
		time.Sleep(20 * time.Millisecond)
	}
	steer, err := c.Submit(ctx, chat.SubmitRequest{ThreadID: "thread-1", Text: "two", Images: []chat.Image{image}, Steer: true})
	if err != nil || steer.InTurn {
		t.Fatalf("a steer with images is queued: %+v %v", steer, err)
	}
	if err := os.WriteFile(filepath.Join(f.dir, "release"), nil, 0o600); err != nil {
		t.Fatal(err)
	}
	collect(t, sub, 2)
	inputs, _ := filepath.Glob(filepath.Join(f.dir, "input-*.json"))
	if len(inputs) != 2 {
		t.Fatalf("two runner inputs: %v", inputs)
	}
	for _, path := range inputs {
		data, _ := os.ReadFile(path)
		if !strings.Contains(string(data), `"images":[{"mime_type":"image/png","data":"AAAA"}]`) {
			t.Fatalf("the runner gets the images: %s", data)
		}
	}

	// A kept not_started input with an image runs again with it.
	g := newFixture(t)
	stamp := now()
	in := Input{ID: "img1", ThreadID: "thread-1", Root: g.root, Client: "chat", Text: "hello",
		Images: []json.RawMessage{json.RawMessage(`{"mime_type":"image/png","data":"BBBB"}`)}, State: StateNotStarted,
		Runner: "/absent", CreatedAt: stamp, UpdatedAt: stamp}
	if err := save(g.home, in); err != nil {
		t.Fatal(err)
	}
	retry := g.runner(`cp "$(sed -n '/^--input$/{n;p;}' "$DIR/args")" "$DIR/input.json"
` + helloAndGo + `printf '%s\n' '` + finishedLine + `' '"persisted"'
`)
	out, err := Retry(ctx, g.turn(retry), "img1", false)
	if err != nil || out.Result != Saved {
		t.Fatalf("%+v %v", out, err)
	}
	if got := g.read("input.json"); !strings.Contains(got, `"images":[{"mime_type":"image/png","data":"BBBB"}]`) || !strings.Contains(got, `"text":"hello"`) {
		t.Fatalf("the retry sends the message whole: %s", got)
	}
}
