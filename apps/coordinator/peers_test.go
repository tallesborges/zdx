//go:build unix

package coordinator

import (
	"bufio"
	"context"
	"encoding/json"
	"net"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/tallesborges/zdx/apps/shared/protocol"
)

// peerOpCase answers a Send_Orchestrator_Message thread control with one
// peer_message effect for orc-2 (routed to topic 9), as Rust plans it.
const peerOpCase = `case " $* " in *" thread-op "*)
IFS= read -r line
printf '%s\n' "$line" >> "$DIR/ops"
case "$line" in
*coordinator_open_profile_thread*) echo '{"reply":"thread_opened","thread_id":"orc-1","profile":"orchestrator"}';;
*coordinator_thread_control*) echo '{"reply":"thread_control","output":{"ok":true,"data":{"status":"queued"}},"workers":[],"effects":[{"effect":"peer_message","thread_id":"orc-2","title":"Next steps","url":"https://t.me/c/1/9","route":{"chat":-100,"topic":9},"root":"/tmp","text":"[Message from orchestrator thread orc-1] hello peer","message":"hello peer","source_thread_id":"orc-1","source_title":"Implement","source_url":"https://t.me/c/1/5"}],"events":[],"touched":[],"next_prompt_id":1}';;
*) echo '{"reply":"error","message":"unexpected"}';;
esac
exit 0;;
esac
`

// A Send_Orchestrator_Message call queues one turn on the other
// orchestrator: never a steer, announced first with a peer_message event,
// and linked from the sender's turn_ended. The sender's call carries the
// user's text as its origin; the receiving turn's own call reports a peer
// origin, so Rust refuses it a message back (no loop).
func TestServerQueuesAPeerMessageAsAnotherOrchestratorsTurn(t *testing.T) {
	t.Parallel()
	f := newFixture(t)
	runner := f.runner(peerOpCase + helloAndGo + `printf '%s\n' '{"tool_call":{"id":1,"tool":"Send_Orchestrator_Message","input":{"thread_id":"orc-2","message":"hello peer"}}}'
IFS= read -r r1; printf '%s\n' "$r1" >> "$DIR/replies"
printf '%s\n' '` + finishedLine + `' '"persisted"'
`)
	served(t, f, runner, []string{"PATH=/usr/bin:/bin"})

	conn, err := net.Dial("unix", protocol.SocketPath(f.home))
	if err != nil {
		t.Fatal(err)
	}
	defer conn.Close()
	if _, err := conn.Write([]byte(`{"op":"subscribe","thread_id":"orc-2"}` + "\n")); err != nil {
		t.Fatal(err)
	}
	peerEvents := bufio.NewReader(conn)
	if ack, _ := peerEvents.ReadBytes('\n'); !strings.Contains(string(ack), `"ok"`) {
		t.Fatalf("subscribe: %s", ack)
	}

	events := followProfile(t, f.home, f.root, nil)
	ended := events[len(events)-1]
	sends, _ := ended["peer_messages"].([]any)
	if len(sends) != 1 || sends[0].(map[string]any)["thread_id"] != "orc-2" || sends[0].(map[string]any)["url"] != "https://t.me/c/1/9" {
		t.Fatalf("the sender's turn links the queued message: %v\nreplies %q\nops %q", ended, f.read("replies"), f.read("ops"))
	}

	_ = conn.SetReadDeadline(time.Now().Add(30 * time.Second))
	var seen []map[string]any
	for {
		raw, err := peerEvents.ReadBytes('\n')
		if err != nil {
			t.Fatalf("orc-2 events %v: %v", seen, err)
		}
		var msg map[string]any
		_ = json.Unmarshal(raw, &msg)
		ev, _ := msg["event"].(map[string]any)
		if ev == nil {
			continue
		}
		seen = append(seen, ev)
		if ev["type"] == "turn_ended" {
			break
		}
	}
	if seen[0]["type"] != "peer_message" {
		t.Fatalf("the message is announced before its turn: %v", seen)
	}
	peer, _ := seen[0]["peer"].(map[string]any)
	if peer["source_thread_id"] != "orc-1" || peer["message"] != "hello peer" || peer["source_url"] != "https://t.me/c/1/5" {
		t.Fatalf("peer event: %v", seen[0])
	}
	if route, _ := seen[0]["route"].(map[string]any); route["chat"] != float64(-100) || route["topic"] != float64(9) {
		t.Fatalf("peer event route: %v", seen[0])
	}
	if seen[1]["type"] != "turn_started" || seen[1]["kind"] != "peer_message" {
		t.Fatalf("the message runs as its own turn: %v", seen[1])
	}

	var origins []map[string]any
	for _, line := range strings.Split(strings.TrimSpace(f.read("ops")), "\n") {
		var call map[string]any
		_ = json.Unmarshal([]byte(line), &call)
		if call["op"] == "coordinator_thread_control" {
			origin, _ := call["turn_origin"].(map[string]any)
			origin["owner"] = call["owner_thread_id"]
			origins = append(origins, origin)
		}
	}
	if len(origins) != 2 {
		t.Fatalf("one call per turn: %v", origins)
	}
	for _, o := range origins {
		texts, _ := o["user_texts"].([]any)
		switch o["owner"] {
		case "orc-1":
			if o["peer"] != false || len(texts) != 0 {
				t.Fatalf("a submit without authored text names nothing: %v", o)
			}
		case "orc-2":
			if o["peer"] != true || len(texts) != 0 {
				t.Fatalf("the receiving turn is peer caused and has no user text: %v", o)
			}
		default:
			t.Fatalf("unexpected owner: %v", o)
		}
	}
	if replies := f.read("replies"); strings.Count(replies, `"status":"queued"`) != 2 {
		t.Fatalf("each call gets the runner's answer: %q", replies)
	}
}

// A worker result that a peer-caused turn's prompt produced is peer caused
// too: the loop guard also holds through workers.
func TestPeerCausedWorkStaysPeerCaused(t *testing.T) {
	t.Parallel()
	s := &Server{workers: workerState{byID: map[string]*worker{}}}
	answer := workerAnswer{}
	answer.Workers = append(answer.Workers, struct {
		ThreadID string            `json:"thread_id"`
		Owner    string            `json:"owner_thread_id"`
		Root     string            `json:"root"`
		Status   string            `json:"status"`
		Queue    []queuedPrompt    `json:"queue"`
		Steers   []json.RawMessage `json:"steers"`
	}{ThreadID: "w-1", Owner: "orc-2", Queue: []queuedPrompt{{ID: 3, Requester: "orc-2"}, {ID: 7, Requester: "orc-2"}, {ID: 8, Requester: "orc-9"}}})
	answer.Effects = []workerEffect{{Effect: "steer_pending", ThreadID: "w-2", SteerID: 9, Requester: "orc-2"}}
	s.markPeerWork("orc-2", 7, answer)
	if s.workers.peerPrompts[3] || !s.workers.peerPrompts[7] || s.workers.peerPrompts[8] || !s.workers.peerSteers[9] {
		t.Fatalf("only this call's prompts and steers of the turn are marked: %v %v", s.workers.peerPrompts, s.workers.peerSteers)
	}

	// A peer-caused steer that turns into a prompt keeps the mark.
	w := &worker{id: "w-2", run: &runSteer{pending: []pendingSteer{{id: 9, text: "x", requester: "orc-2"}}}}
	s.settleWorkerSteers(w, execResult{injected: map[string]bool{}, closed: true}, false)
	if len(w.queue) != 1 || !s.workers.peerPrompts[w.queue[0].ID] || s.workers.peerSteers[9] {
		t.Fatalf("the queued steer is peer caused: %v %v %v", w.queue, s.workers.peerPrompts, s.workers.peerSteers)
	}

	// A batch with one peer-caused result is a peer-caused turn.
	home := t.TempDir()
	s.Home = home
	mk := func(id uint64, peer bool) *queued {
		turn, in, err := Accept(Turn{Home: home, Root: home, ThreadID: "orc-2", Text: "u", Client: "service", Profile: true, Runner: "/usr/bin/true"})
		if err != nil {
			t.Fatal(err)
		}
		return &queued{id: id, turn: turn, input: in, kind: "worker_update", peer: peer}
	}
	batched, ok := s.batchInputs("orc-2", mk(1, false), []*queued{mk(2, true)})
	if !ok || !batched.peer {
		t.Fatalf("batch: %v %v", ok, batched.peer)
	}
}

// Only a submit's authored_text names an orchestrator: the composed text
// (replied-to messages, handoff seeds, attachment notes) never does. A
// steered user message adds its authored text only once the runner reports
// it read (user_message_injected): one still pending, or left to run as a
// later turn, names nothing in this one.
func TestTurnOriginCarriesOnlyAuthoredTextTheTurnRead(t *testing.T) {
	t.Parallel()
	f := newFixture(t)
	runner := f.runner(threadOpCase + helloAndGo + `for i in $(seq 1 200); do [ -f "$DIR/steered" ] && break; sleep 0.05; done
steer=""; prev=""; for a in "$@"; do [ "$prev" = "--steer-file" ] && steer="$a"; prev="$a"; done
for i in $(seq 1 200); do [ "$(wc -l < "$steer")" -ge 3 ] && break; sleep 0.05; done
for n in 1 2; do
  id=$(sed -n "${n}p" "$steer" | sed 's/.*"id":"\([0-9]*\)".*/\1/')
  printf '{"event":{"type":"user_message_injected","id":"%s","source":"user","text":"x"}}\n' "$id"
done
printf '%s\n' '{"tool_call":{"id":1,"tool":"Send_Orchestrator_Message","input":{"thread_id":"orc-2","message":"x"}}}'
IFS= read -r r1
printf '%s\n' '` + finishedLine + `' '"persisted"'
`)
	served(t, f, runner, []string{"PATH=/usr/bin:/bin"})
	send := func(line string) {
		conn, err := net.Dial("unix", protocol.SocketPath(f.home))
		if err != nil {
			return
		}
		defer conn.Close()
		_, _ = conn.Write([]byte(line + "\n"))
		_, _ = bufio.NewReader(conn).ReadBytes('\n')
	}
	conn, err := net.Dial("unix", protocol.SocketPath(f.home))
	if err != nil {
		t.Fatal(err)
	}
	defer conn.Close()
	first, _ := json.Marshal(map[string]any{"op": "submit", "thread_id": "orc-1", "root": f.root, "ordinary": false, "follow": "turn",
		"text": "[Replying to bot: https://t.me/c/1/7] tell orc-2", "authored_text": "tell orc-2"})
	if _, err := conn.Write(append(first, '\n')); err != nil {
		t.Fatal(err)
	}
	_ = conn.SetReadDeadline(time.Now().Add(30 * time.Second))
	r := bufio.NewReader(conn)
	steered := false
	for {
		raw, err := r.ReadBytes('\n')
		if err != nil {
			t.Fatalf("stream ended: %v", err)
		}
		var msg map[string]any
		_ = json.Unmarshal(raw, &msg)
		ev, _ := msg["event"].(map[string]any)
		if ev == nil {
			continue
		}
		if ev["type"] == "turn_started" && !steered {
			steered = true
			for _, s := range []map[string]any{
				{"text": "[Handoff from thread orc-8] generated background", "authored_text": "and orc-3"},
				{"text": "[Replying to bot: orc-9] composed only"},
				{"text": "never read", "authored_text": "and orc-4"},
			} {
				line, _ := json.Marshal(map[string]any{"op": "submit", "thread_id": "orc-1", "root": f.root, "ordinary": false, "delivery": "steer",
					"text": s["text"], "authored_text": s["authored_text"]})
				send(string(line))
			}
			if err := os.WriteFile(filepath.Join(f.dir, "steered"), nil, 0o600); err != nil {
				t.Fatal(err)
			}
		}
		if ev["type"] == "turn_ended" {
			break
		}
	}
	var call map[string]any
	for _, line := range strings.Split(strings.TrimSpace(f.read("ops")), "\n") {
		_ = json.Unmarshal([]byte(line), &call)
		if call["op"] == "coordinator_thread_control" {
			break
		}
	}
	got, _ := json.Marshal(call["turn_origin"])
	if string(got) != `{"peer":false,"route":null,"user_texts":["tell orc-2","and orc-3"]}` {
		t.Fatalf("turn origin: %s", got)
	}
}

// A message goes only where it was authorized: a thread that answers in
// another topic now (alias or resumed topic), or has no known workspace, is
// refused with nothing posted or queued. Queued, it keeps the authorized
// route and workspace, and the thread keeps that workspace for later
// worker updates.
func TestPeerMessageKeepsItsAuthorizedRouteAndWorkspace(t *testing.T) {
	t.Parallel()
	home := t.TempDir()
	topicA, topicB := int64(9), int64(10)
	routeA := &Route{Chat: -100, Topic: &topicA}
	s := &Server{Home: home, Runner: "/usr/bin/true", ctx: context.Background(), subs: map[*subscriber]struct{}{}, threads: map[string]*threadState{
		"moved":  {route: &Route{Chat: -100, Topic: &topicB}, root: "/r"},
		"fresh":  {},
		"ready":  {running: &running{}},
		"sender": {running: &running{}},
	}}
	renderer := &subscriber{renderer: true, out: make(chan []byte, 8), done: make(chan struct{})}
	s.subs[renderer] = struct{}{}
	root := t.TempDir()
	msg := func(id string, route *Route, root *string) peerMessage {
		return peerMessage{ThreadID: id, Route: route, Root: root, Text: "t", Message: "m", SourceThread: "sender"}
	}
	for name, c := range map[string]struct {
		m    peerMessage
		want string
	}{
		"another topic":   {msg("moved", routeA, &root), "answers in another conversation"},
		"no route named":  {msg("moved", nil, &root), "answers in another conversation"},
		"no workspace":    {msg("fresh", routeA, nil), "no known workspace"},
		"empty workspace": {msg("fresh", routeA, new(string)), "no known workspace"},
	} {
		if err := s.queuePeerMessage("sender", c.m); err == nil || !strings.Contains(err.Error(), c.want) {
			t.Fatalf("%s: %v", name, err)
		}
	}
	if len(renderer.out) != 0 || len(s.threads["moved"].queue) != 0 || len(s.threads["fresh"].queue) != 0 || len(s.threads["sender"].running.peerSends) != 0 {
		t.Fatal("a refused message posts and queues nothing")
	}
	if entries, _ := os.ReadDir(filepath.Join(home, "state", "coordinator", "inputs")); len(entries) != 0 {
		t.Fatalf("a refused message keeps no input: %v", entries)
	}

	if err := s.queuePeerMessage("sender", msg("ready", routeA, &root)); err != nil {
		t.Fatal(err)
	}
	th := s.threads["ready"]
	if len(th.queue) != 1 || !sameRoute(th.queue[0].turn.Route, routeA) || th.queue[0].turn.Root != root || th.root != root || !sameRoute(th.route, routeA) {
		t.Fatalf("queued with the authorized route and workspace: %+v %+v", th, th.queue)
	}
	if ev := string(<-renderer.out); !strings.Contains(ev, `"type":"peer_message"`) || !strings.Contains(ev, `"topic":9`) {
		t.Fatalf("notice: %s", ev)
	}
	if sends := s.threads["sender"].running.peerSends; len(sends) != 1 || sends[0].ThreadID != "ready" {
		t.Fatalf("receipt: %+v", sends)
	}
}
