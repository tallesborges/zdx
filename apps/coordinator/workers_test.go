//go:build unix

package coordinator

import (
	"bufio"
	"encoding/json"
	"fmt"
	"net"
	"strings"
	"testing"
	"time"

	"github.com/tallesborges/zdx/apps/shared/protocol"
)

// threadOpCase answers the runner's `engine thread-op` lines in a fake
// runner: each line is recorded in $DIR/ops.
const threadOpCase = `case " $* " in *" thread-op "*)
IFS= read -r line
printf '%s\n' "$line" >> "$DIR/ops"
printf '%s\n' "$*" >> "$DIR/opargs"
case "$line" in
*coordinator_open_profile_thread*) echo '{"reply":"thread_opened","thread_id":"orc-1","profile":"orchestrator"}';;
*coordinator_thread_control*) echo '{"reply":"thread_control","output":{"ok":true,"data":{"ran":true}},"created":null}';;
*) echo '{"reply":"error","message":"unexpected"}';;
esac
exit 0;;
esac
`

// followProfile submits a followed profile turn on orc-1 and returns its
// events until turn_ended.
func followProfile(t *testing.T, home, root string, during func()) []map[string]any {
	t.Helper()
	conn, err := net.Dial("unix", protocol.SocketPath(home))
	if err != nil {
		t.Fatal(err)
	}
	defer conn.Close()
	line, _ := json.Marshal(map[string]any{"op": "submit", "thread_id": "orc-1", "root": root, "ordinary": false, "text": "go", "follow": "turn"})
	if _, err := conn.Write(append(line, '\n')); err != nil {
		t.Fatal(err)
	}
	_ = conn.SetReadDeadline(time.Now().Add(30 * time.Second))
	r := bufio.NewReader(conn)
	var events []map[string]any
	started := false
	for {
		raw, err := r.ReadBytes('\n')
		if err != nil {
			t.Fatalf("stream ended: %v %v", events, err)
		}
		var msg map[string]any
		_ = json.Unmarshal(raw, &msg)
		if msg["reply"] == "error" {
			t.Fatalf("submit: %v", msg)
		}
		ev, _ := msg["event"].(map[string]any)
		if ev == nil {
			continue
		}
		events = append(events, ev)
		if ev["type"] == "turn_started" && !started && during != nil {
			started = true
			go during()
		}
		if ev["type"] == "turn_ended" {
			return events
		}
	}
}

// A profile turn's thread-control call runs once, through the runner, as
// the turn's own thread (owner orc-1, with the coordinator's workers); a
// tool that is not a thread control is refused here and never reaches the
// runner. The model is offered the served thread controls.
func TestServerRunsAProfileTurnsServedThreadControlsOnly(t *testing.T) {
	t.Parallel()
	f := newFixture(t)
	runner := f.runner(threadOpCase + helloAndGo + `cp "$(sed -n '/^--input$/{n;p;}' "$DIR/args")" "$DIR/input.json"
printf '%s\n' '{"tool_call":{"id":1,"tool":"Get_Thread_Status","input":{}}}'
IFS= read -r r1; printf '%s\n' "$r1" >> "$DIR/replies"
printf '%s\n' '{"tool_call":{"id":2,"tool":"Invoke_Subagent","input":{"prompt":"y"}}}'
IFS= read -r r2; printf '%s\n' "$r2" >> "$DIR/replies"
printf '%s\n' '` + finishedLine + `' '"persisted"'
`)
	served(t, f, runner, []string{"PATH=/usr/bin:/bin"})
	followProfile(t, f.home, f.root, nil)

	var input map[string]any
	if err := json.Unmarshal([]byte(f.read("input.json")), &input); err != nil || input["client"] != "service" {
		t.Fatalf("a profile turn is a service turn: %v %v", input, err)
	}
	if controls, _ := json.Marshal(input["thread_controls"]); string(controls) != `["Create_Thread","Send_Thread_Message","Get_Thread_Status","Update_Thread","Remove_Thread_Prompt","Cancel_Thread","Send_Orchestrator_Message"]` {
		t.Fatalf("the served thread controls are offered: %s", controls)
	}
	if profile, ok := input["profile"].([]any); !ok || len(profile) != 0 {
		t.Fatalf("the turn carries its (no) workers: %v", input["profile"])
	}
	if input["worker_exec"] != float64(WorkerExec) {
		t.Fatalf("a profile turn names the worker exec contract: %v", input["worker_exec"])
	}
	ops := strings.Split(strings.TrimSpace(f.read("ops")), "\n")
	if len(ops) != 2 || !strings.Contains(ops[0], "coordinator_open_profile_thread") {
		t.Fatalf("the thread is opened, then one call runs: %q", ops)
	}
	var call map[string]any
	_ = json.Unmarshal([]byte(ops[1]), &call)
	if call["op"] != "coordinator_thread_control" || call["owner_thread_id"] != "orc-1" || call["tool"] != "Get_Thread_Status" {
		t.Fatalf("the call acts for the turn's thread: %v", call)
	}
	// The thread control goes with --worker-exec; opening the thread does
	// not decide on workers.
	opargs := strings.Split(strings.TrimSpace(f.read("opargs")), "\n")
	if len(opargs) != 2 || strings.Contains(opargs[0], "--worker-exec") || !strings.Contains(opargs[1], fmt.Sprintf("--worker-exec %d", WorkerExec)) {
		t.Fatalf("thread-op arguments: %q", opargs)
	}
	replies := strings.Split(strings.TrimSpace(f.read("replies")), "\n")
	if len(replies) != 2 || !strings.Contains(replies[0], `"id":1`) || !strings.Contains(replies[0], `"ran":true`) ||
		!strings.Contains(replies[1], `"id":2`) || !strings.Contains(replies[1], "not_served") {
		t.Fatalf("one answer per call, the unserved one refused: %q", replies)
	}
}

// Status names the profile the runner opened a thread with, and null for
// a thread this server did not open as a profile thread.
func TestServerStatusNamesTheProfileItOpened(t *testing.T) {
	t.Parallel()
	f := newFixture(t)
	runner := f.runner(threadOpCase + helloAndGo + `printf '%s\n' '` + finishedLine + `' '"persisted"'
`)
	served(t, f, runner, []string{"PATH=/usr/bin:/bin"})
	followProfile(t, f.home, f.root, nil)
	profileOf := func(thread string) any {
		report, _ := raw(t, f.home, `{"op":"status","thread_id":"`+thread+`"}`)["report"].(map[string]any)
		threads, _ := report["threads"].([]any)
		if len(threads) != 1 {
			t.Fatalf("status of %s: %v", thread, report)
		}
		return threads[0].(map[string]any)["profile"]
	}
	if got := profileOf("orc-1"); got != "orchestrator" {
		t.Fatalf("profile of the opened thread: %v", got)
	}
	if got := profileOf("plain-1"); got != nil {
		t.Fatalf("profile of a thread not opened as one: %v", got)
	}
}

// A thread-control call that arrives once the turn is cancelled is
// refused turn_ended and never runs.
func TestServerRefusesAThreadControlAfterCancel(t *testing.T) {
	t.Parallel()
	f := newFixture(t)
	runner := f.runner(threadOpCase + helloAndGo + `trap 'printf "%s\n" "{\"tool_call\":{\"id\":7,\"tool\":\"Create_Thread\",\"input\":{\"prompt\":\"late\"}}}"; IFS= read -r r; printf "%s\n" "$r" >> "$DIR/replies"; printf "%s\n" "{\"event\":{\"type\":\"turn_finished\",\"status\":{\"status\":\"interrupted\"},\"final_text\":\"\",\"messages\":[],\"prior_message_count\":0}}" "\"persisted\""; exit 0' INT
touch "$DIR/running"
sleep 30 &
wait
`)
	served(t, f, runner, []string{"PATH=/usr/bin:/bin"})
	events := followProfile(t, f.home, f.root, func() {
		for i := 0; i < 100 && !f.exists("running"); i++ {
			time.Sleep(50 * time.Millisecond)
		}
		// Not raw: t.Fatal must not run off the test goroutine.
		if conn, err := net.Dial("unix", protocol.SocketPath(f.home)); err == nil {
			_, _ = conn.Write([]byte(`{"op":"cancel","thread_id":"orc-1"}` + "\n"))
			_, _ = bufio.NewReader(conn).ReadBytes('\n')
			conn.Close()
		}
	})
	if events[len(events)-1]["type"] != "turn_ended" {
		t.Fatalf("%v", events)
	}
	if reply := f.read("replies"); !strings.Contains(reply, `"id":7`) || !strings.Contains(reply, "turn_ended") {
		t.Fatalf("the late call is refused: %q", reply)
	}
	if strings.Contains(f.read("ops"), "coordinator_thread_control") {
		t.Fatalf("the late call ran: %q", f.read("ops"))
	}
}

// A worker event goes to the renderer and the owner's subscribers only:
// one with no owner (a prompt for a thread that is not a managed worker)
// reaches the renderer and no follower of any turn; an owned one also
// reaches the owner's thread subscribers, with the owner's route.
func TestWorkerEventsReachTheRendererAndTheOwnerOnly(t *testing.T) {
	t.Parallel()
	topic := int64(5)
	s := &Server{threads: map[string]*threadState{"orc-1": {route: &Route{Chat: -100, Topic: &topic}}}, subs: map[*subscriber]struct{}{},
		workers: workerState{byID: map[string]*worker{"w-1": {id: "w-1", owner: "orc-1"}}, mirrors: map[string]*workerMirror{}}}
	sub := func(sb *subscriber) *subscriber {
		sb.out, sb.done = make(chan []byte, 8), make(chan struct{})
		s.subs[sb] = struct{}{}
		return sb
	}
	renderer := sub(&subscriber{renderer: true})
	follower := sub(&subscriber{input: 7})
	owner := sub(&subscriber{thread: "orc-1"})
	other := sub(&subscriber{thread: "orc-2"})
	s.workerEvent(json.RawMessage(`{"kind":"prompted","worker_thread_id":"nobody","prompt":"x"}`))
	s.workerEvent(json.RawMessage(`{"kind":"prompted","worker_thread_id":"w-1","prompt":"y"}`))
	got := func(sb *subscriber) []string {
		var out []string
		for {
			select {
			case data := <-sb.out:
				out = append(out, string(data))
			default:
				return out
			}
		}
	}
	r := got(renderer)
	if len(r) != 2 || !strings.Contains(r[0], `"owner_thread_id":null`) || !strings.Contains(r[0], `"route":null`) ||
		!strings.Contains(r[1], `"owner_thread_id":"orc-1"`) || !strings.Contains(r[1], `"route":{"chat":-100,"topic":5}`) {
		t.Fatalf("renderer: %q", r)
	}
	if f, o, x := got(follower), got(owner), got(other); len(f) != 0 || len(o) != 1 || !strings.Contains(o[0], `"prompt":"y"`) || len(x) != 0 {
		t.Fatalf("follower %q, owner %q, other %q", f, o, x)
	}
}
