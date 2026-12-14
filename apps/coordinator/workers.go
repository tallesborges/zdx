//go:build unix

package coordinator

import (
	"bufio"
	"context"
	"encoding/json"
	"fmt"
	"log"
	"os"
	"os/exec"
	"path/filepath"
	"sort"
	"strconv"
	"strings"
	"sync"
	"time"
)

// ServedThreadControls are the orchestrator tools this coordinator runs
// for a persistent-profile turn; the model is offered no other thread
// control (child input thread_controls).
var ServedThreadControls = []string{"Create_Thread", "Send_Thread_Message", "Get_Thread_Status", "Update_Thread", "Remove_Thread_Prompt", "Cancel_Thread", "Send_Orchestrator_Message"}

func servedControl(tool string) bool {
	for _, name := range ServedThreadControls {
		if strings.EqualFold(name, tool) {
			return true
		}
	}
	return false
}

// worker is one worker thread this coordinator runs: an ordinary thread
// whose prompts run, one at a time, as `zdx --thread <id> exec` of the
// runner binary, created by an orchestrator thread's Create_Thread. Its
// results go back to that thread as `[worker update]` input, steered into
// its running turn or queued (update_delivery). It lives in memory: a
// coordinator that stops stops its workers.
type worker struct {
	id, owner, root string
	// model is the `-m` its prompts run with ("" follows the root's config).
	model       string
	status      string
	queue       []queuedPrompt
	steers      []json.RawMessage
	latestFinal *string
	lastError   *string
	// running: a loop runs its queue; stop ends the running prompt, and
	// cancelling says a cancel did (it then ends cancelled).
	running    bool
	stop       func()
	cancelling bool
	// run is the steering of the running prompt, nil when it takes none.
	run *runSteer
	// touched orders the workers newest first (Rust touched_at): set when
	// the worker is created, attached, or prompted, and when a prompt
	// starts or ends.
	touched uint64
	// tools are the running prompt's calls in flight, in start order (the
	// newest is current_tool); lastActivity and turnStarted time it.
	tools        []workerTool
	lastActivity time.Time
	turnStarted  time.Time
	// requester is the thread that queued the running prompt (Rust
	// running_requester): its result is owed there.
	requester string
}

// workerTool is one tool call in flight (Rust WorkerTool).
type workerTool struct {
	id, name, input string
}

// workerMirror is a worker's legacy mirror topic (Rust WorkerMirror) and
// its link, as the runner reads them (`coordinator_worker_mirrors`).
type workerMirror struct {
	mirror json.RawMessage
	url    *string
}

// runSteer is one running prompt's steering, as the engine service's
// RunSteer: its steer file (`zdx exec --steer-file`), the steers written to
// it, and what the child reported.
type runSteer struct {
	path    string
	open    bool
	pending []pendingSteer
	// injected are the steers the child reported as added so far.
	injected map[string]bool
}

type pendingSteer struct {
	id        uint64
	text      string
	requester string
}

type queuedPrompt struct {
	ID        uint64  `json:"id"`
	Text      string  `json:"text"`
	Requester string  `json:"requester_thread_id"`
	SteerID   *uint64 `json:"steer_id,omitempty"`
}

// snapshot is the worker as Rust's WorkerSnapshot, with its mirror topic
// when it has one.
func (w *worker) snapshot(m *workerMirror) json.RawMessage {
	queue := w.queue
	if queue == nil {
		queue = []queuedPrompt{}
	}
	v := map[string]any{
		"thread_id": w.id, "owner_thread_id": w.owner, "root": w.root, "status": w.status,
		"queue_depth": len(w.queue), "queue": queue, "latest_final_text": w.latestFinal, "last_error": w.lastError,
		"mirror_url": nil, "current_tool": nil, "current_tool_input": nil,
		"seconds_since_last_activity": nil, "turn_elapsed_seconds": nil,
	}
	if m != nil {
		v["mirror_url"], v["mirror"] = m.url, m.mirror
	}
	if n := len(w.tools); n > 0 {
		v["current_tool"] = w.tools[n-1].name
		if in := w.tools[n-1].input; in != "" {
			v["current_tool_input"] = in
		}
	}
	if !w.lastActivity.IsZero() {
		v["seconds_since_last_activity"] = int64(time.Since(w.lastActivity).Seconds())
	}
	if !w.turnStarted.IsZero() {
		v["turn_elapsed_seconds"] = int64(time.Since(w.turnStarted).Seconds())
	}
	if len(w.steers) > 0 {
		v["steers"] = w.steerReceipts()
	}
	data, _ := json.Marshal(v)
	return data
}

// steerReceipts are the receipts with the running prompt's reports
// applied: a pending steer the child already added shows as injected
// (Rust steer_receipts).
func (w *worker) steerReceipts() []json.RawMessage {
	if w.run == nil || len(w.run.injected) == 0 {
		return w.steers
	}
	out := make([]json.RawMessage, 0, len(w.steers))
	for _, r := range w.steers {
		var head struct {
			SteerID uint64 `json:"steer_id"`
			State   string `json:"state"`
		}
		if json.Unmarshal(r, &head) == nil && head.State == "pending" && w.run.injected[strconv.FormatUint(head.SteerID, 10)] {
			var full map[string]json.RawMessage
			_ = json.Unmarshal(r, &full)
			full["state"] = json.RawMessage(`"injected"`)
			r, _ = json.Marshal(full)
		}
		out = append(out, r)
	}
	return out
}

// recordActivity applies one activity of the running prompt (Rust
// record_activity; the runner already cut the input to its preview).
func (w *worker) recordActivity(activity json.RawMessage) {
	var a struct {
		Kind string `json:"kind"`
		ID   string `json:"id"`
		Name string `json:"name"`
		Arg  string `json:"arg"`
	}
	if json.Unmarshal(activity, &a) != nil {
		return
	}
	w.lastActivity = time.Now()
	switch a.Kind {
	case "tool_started":
		w.tools = append(w.tools, workerTool{id: a.ID, name: a.Name})
	case "tool_finished":
		kept := w.tools[:0]
		for _, t := range w.tools {
			if t.id != a.ID {
				kept = append(kept, t)
			}
		}
		w.tools = kept
	case "tool_input":
		for i := range w.tools {
			if w.tools[i].id == a.ID {
				w.tools[i].input = a.Arg
			}
		}
	}
}

// receipt is one steer receipt (Rust SteerReceipt).
func receipt(id uint64, state string, promptID *uint64, reason string) json.RawMessage {
	v := map[string]any{"steer_id": id, "state": state}
	if promptID != nil {
		v["prompt_id"] = *promptID
	}
	if reason != "" {
		v["reason"] = reason
	}
	data, _ := json.Marshal(v)
	return data
}

// recordReceipt keeps r as w's receipt of its steer (replacing an older
// one), the newest 20.
func (w *worker) recordReceipt(r json.RawMessage) {
	var id struct {
		SteerID uint64 `json:"steer_id"`
	}
	_ = json.Unmarshal(r, &id)
	for i, old := range w.steers {
		var o struct {
			SteerID uint64 `json:"steer_id"`
		}
		if json.Unmarshal(old, &o) == nil && o.SteerID == id.SteerID {
			w.steers[i] = r
			return
		}
	}
	w.steers = append(w.steers, r)
	if len(w.steers) > 20 {
		w.steers = w.steers[len(w.steers)-20:]
	}
}

// workerState is the Server's worker bookkeeping (under s.mu).
type workerState struct {
	byID         map[string]*worker
	nextPromptID uint64
	// mirrors are the workers' legacy mirror topics, read when the server
	// starts (Rust recover_mirrors), managed or not.
	mirrors map[string]*workerMirror
	touch   uint64
	// ctl is held while a thread-control call is answered and applied:
	// no worker starts or ends a prompt meanwhile, so the runner decides
	// on the workers exactly as they are.
	ctl sync.Mutex
	// updating counts results whose update text is still being written,
	// per owner: the owner is not settled meanwhile.
	updating map[string]int
	// peerPrompts and peerSteers are the prompt and steer ids a peer-caused
	// turn queued or steered: their results are peer caused too
	// (queued.peer), so a loop through workers is refused as well.
	peerPrompts map[uint64]bool
	peerSteers  map[uint64]bool
	wg          sync.WaitGroup
}

// markPeer records a peer-caused prompt or steer id (s.mu held).
func markPeer(set *map[uint64]bool, id uint64) {
	if *set == nil {
		*set = map[uint64]bool{}
	}
	(*set)[id] = true
}

// ownerWorkers are owner's workers as Rust snapshots (s.mu held).
func (s *Server) ownerWorkers(owner string) []json.RawMessage {
	return s.listWorkers(&owner)
}

// listWorkers are the workers (of owner, when set) as Rust snapshots, most
// recently touched first, then by thread id (Rust list_where; s.mu held).
func (s *Server) listWorkers(owner *string) []json.RawMessage {
	var ws []*worker
	for _, w := range s.workers.byID {
		if owner == nil || w.owner == *owner {
			ws = append(ws, w)
		}
	}
	sort.Slice(ws, func(i, j int) bool {
		if ws[i].touched != ws[j].touched {
			return ws[i].touched > ws[j].touched
		}
		return ws[i].id < ws[j].id
	})
	out := []json.RawMessage{}
	for _, w := range ws {
		out = append(out, w.snapshot(s.workers.mirrors[w.id]))
	}
	return out
}

// touchWorker marks w as just touched (s.mu held).
func (s *Server) touchWorker(w *worker) {
	s.workers.touch++
	w.touched = s.workers.touch
}

// workerEvent sends one worker event (Rust WorkerEvent) on the engine
// socket, as the engine service's handle_worker_event does: to the
// renderer and the owner's subscribers, with the owner's route. The owner
// of a created or completed worker is the event's own (the thread that
// queued the prompt); of the others, the worker's owner now, none when it
// is not managed (s.mu not held).
func (s *Server) workerEvent(ev json.RawMessage) {
	var head struct {
		Kind   string `json:"kind"`
		Owner  string `json:"owner_thread_id"`
		Worker string `json:"worker_thread_id"`
	}
	if json.Unmarshal(ev, &head) != nil {
		return
	}
	s.mu.Lock()
	var owner *string
	switch head.Kind {
	case "created", "completed":
		owner = &head.Owner
	default:
		if w := s.workers.byID[head.Worker]; w != nil {
			o := w.owner
			owner = &o
		}
	}
	var route *Route
	thread := ""
	if owner != nil {
		thread = *owner
		if th := s.threads[thread]; th != nil {
			route = th.route
		}
	}
	s.mu.Unlock()
	s.emit(thread, 0, 0, map[string]any{"type": "worker", "owner_thread_id": owner, "route": route, "event": ev})
}

// ownerBusy reports whether a result is still owed to owner: a prompt it
// queued runs or waits on a worker, a steer it sent waits in a running
// prompt, or a result is not yet queued as its update (Rust
// idle_for_requester; results go to the requester, whoever owns the
// worker now; s.mu held).
func (s *Server) ownerBusy(owner string) bool {
	if s.workers.updating[owner] > 0 {
		return true
	}
	for _, w := range s.workers.byID {
		if w.status == "running" && w.requester == owner {
			return true
		}
		for _, p := range w.queue {
			if p.Requester == owner {
				return true
			}
		}
		if w.run != nil {
			for _, st := range w.run.pending {
				if st.requester == owner {
					return true
				}
			}
		}
	}
	return false
}

// workersBusy reports whether any worker runs or waits, or a result is
// not yet queued (Rust all_idle; s.mu held).
func (s *Server) workersBusy() bool {
	for _, n := range s.workers.updating {
		if n > 0 {
			return true
		}
	}
	for _, w := range s.workers.byID {
		if w.status == "running" || len(w.queue) > 0 {
			return true
		}
	}
	return false
}

// plannedWorkers are every worker as the runner gets them for a thread or
// worker control, in list order, with the ones being cancelled and every
// known mirror topic (s.mu held).
func (s *Server) plannedWorkers() ([]json.RawMessage, []string, map[string]json.RawMessage) {
	cancelling := []string{}
	for _, w := range s.workers.byID {
		if w.cancelling {
			cancelling = append(cancelling, w.id)
		}
	}
	sort.Strings(cancelling)
	mirrors := map[string]json.RawMessage{}
	for id, m := range s.workers.mirrors {
		mirrors[id] = m.mirror
	}
	return s.listWorkers(nil), cancelling, mirrors
}

// threadControl runs one thread-control call of threadID's running
// profile turn (Turn.ToolCall): Rust checks it against the thread's
// profile and runs the tool's own rules with this coordinator's workers
// (`zdx engine thread-op`); a worker it created is run here. The call acts
// for threadID only.
func (s *Server) threadControl(threadID, configRoot, tool string, input json.RawMessage, touched func(string)) json.RawMessage {
	refuse := func(code, message string) json.RawMessage {
		out, _ := json.Marshal(map[string]any{"ok": false, "error": map[string]string{"code": code, "message": message}})
		return out
	}
	if !servedControl(tool) {
		return refuse("not_served", fmt.Sprintf("`%s` is not served by this coordinator; it serves %s", tool, strings.Join(ServedThreadControls, " and ")))
	}
	s.workers.ctl.Lock()
	defer s.workers.ctl.Unlock()
	s.mu.Lock()
	workers, cancelling, mirrors := s.plannedWorkers()
	steerFiles := map[string]string{}
	for _, w := range s.workers.byID {
		if w.run != nil && w.run.open && !w.cancelling && w.status == "running" {
			steerFiles[w.id] = w.run.path
		}
	}
	next := s.workers.nextPromptID + 1
	origin := s.turnOrigin(threadID)
	s.mu.Unlock()
	line, _ := json.Marshal(map[string]any{"op": "coordinator_thread_control", "owner_thread_id": threadID, "config_root": configRoot,
		"tool": tool, "input": input, "workers": workers, "cancelling": cancelling, "steer_files": steerFiles, "mirrors": mirrors, "next_prompt_id": next,
		"turn_origin": origin})
	reply, err := s.runWorkerOp(context.Background(), line)
	if err != nil {
		// The call may have written (a worker thread, a title): never run
		// again; the tool says it failed.
		return refuse("internal", err.Error())
	}
	var answer workerAnswer
	if json.Unmarshal(reply, &answer) != nil || answer.Reply != "thread_control" {
		return refuse("internal", "the runner did not run the thread control: "+answer.Message)
	}
	s.mu.Lock()
	s.applyWorkerAnswer(answer)
	if peer, _ := origin["peer"].(bool); peer {
		s.markPeerWork(threadID, next, answer)
	}
	// The workers the turn created or prompted (Rust's touched_worker_id).
	var out struct {
		OK   bool `json:"ok"`
		Data struct {
			ThreadID string `json:"thread_id"`
			Worker   struct {
				ThreadID string `json:"thread_id"`
			} `json:"worker"`
		} `json:"data"`
	}
	if (strings.EqualFold(tool, "Create_Thread") || strings.EqualFold(tool, "Send_Thread_Message")) && json.Unmarshal(answer.Output, &out) == nil && out.OK {
		if id := out.Data.ThreadID; id != "" {
			touched(id)
		} else if id := out.Data.Worker.ThreadID; id != "" {
			touched(id)
		}
	}
	s.startWorkers()
	s.mu.Unlock()
	// Under the worker lock: no prompt of a worker this call started runs
	// before its created and prompted events are out.
	for _, ev := range answer.Events {
		s.workerEvent(ev)
	}
	output := answer.Output
	for _, e := range answer.Effects {
		if e.Effect != "peer_message" {
			continue
		}
		if err := s.queuePeerMessage(threadID, e.peer()); err != nil {
			log.Printf("zdx-go coordinator: thread %s: message for orchestrator %s not queued: %v", threadID, e.ThreadID, err)
			output = refuse("send_orchestrator_message_failed", "The message was not queued: "+err.Error())
		}
	}
	return output
}

// markPeerWork marks the prompts and steers a peer-caused turn of owner
// queued in this call (ids from next on) as peer caused (s.mu held).
func (s *Server) markPeerWork(owner string, next uint64, answer workerAnswer) {
	for _, c := range answer.Workers {
		for _, p := range c.Queue {
			if p.ID >= next && p.Requester == owner {
				markPeer(&s.workers.peerPrompts, p.ID)
			}
		}
	}
	for _, e := range answer.Effects {
		if e.Effect == "steer_pending" && e.Requester == owner {
			markPeer(&s.workers.peerSteers, e.SteerID)
		}
	}
}

// peerMessage is a peer_message effect: a message another orchestrator's
// turn queued (Rust tools::orchestrator::PeerMessage).
type peerMessage struct {
	ThreadID     string  `json:"thread_id"`
	Title        *string `json:"title"`
	URL          *string `json:"url"`
	Route        *Route  `json:"route"`
	Root         *string `json:"root"`
	Text         string  `json:"text"`
	Message      string  `json:"message"`
	SourceThread string  `json:"source_thread_id"`
	SourceTitle  *string `json:"source_title"`
	SourceURL    *string `json:"source_url"`
}

// queuePeerMessage queues m as a turn of its orchestrator thread, as a
// worker update is queued: never steered, after what waits there, routed
// to the thread's topic and held for the renderer. Its `peer_message`
// event goes first, so the topic shows the message before the turn's
// status. The sender's running turn records it for its reply's links.
func (s *Server) queuePeerMessage(sender string, m peerMessage) error {
	if s.ctx.Err() != nil {
		return fmt.Errorf("the coordinator is stopping")
	}
	// check refuses what would send the message anywhere but the route and
	// workspace it was authorized for (s.mu held): a thread that answers in
	// another topic now (an alias or a resumed topic), or one without a
	// known workspace.
	check := func(th *threadState) (string, error) {
		root := ""
		if m.Root != nil {
			root = *m.Root
		}
		if th != nil {
			if th.route != nil && !sameRoute(th.route, m.Route) {
				return "", fmt.Errorf("thread %s now answers in another conversation than the one named; name the topic it answers in", m.ThreadID)
			}
			if th.root != "" {
				root = th.root
			}
			if len(th.queue) >= MaxQueued {
				return "", fmt.Errorf("thread %s has %d inputs waiting", m.ThreadID, MaxQueued)
			}
		}
		if root == "" {
			return "", fmt.Errorf("thread %s has no known workspace yet", m.ThreadID)
		}
		return root, nil
	}
	s.mu.Lock()
	root, err := check(s.threads[m.ThreadID])
	s.mu.Unlock()
	if err != nil {
		return err
	}
	t := Turn{Home: s.Home, Root: root, ThreadID: m.ThreadID, Text: m.Text, Client: "service", Route: m.Route, Profile: true,
		Runner: s.Runner, Env: s.Env, HelloTimeout: s.HelloTimeout, CancelGrace: s.CancelGrace}
	t, in, err := Accept(t)
	if err != nil {
		return err
	}
	s.mu.Lock()
	th := s.threads[m.ThreadID]
	if _, err := check(th); err != nil {
		// The thread moved meanwhile: nothing was posted or queued.
		s.mu.Unlock()
		_ = remove(s.Home, in.ID)
		return err
	}
	if th == nil {
		th = &threadState{}
		s.threads[m.ThreadID] = th
	}
	if th.route == nil {
		th.route = m.Route
	}
	if th.root == "" {
		th.root = root
	}
	s.nextID++
	th.queue = append(th.queue, &queued{id: s.nextID, turn: t, input: in, kind: "peer_message", peer: true})
	start := th.running == nil && th.held == nil
	if from := s.threads[sender]; from != nil && from.running != nil {
		from.running.peerSends = append(from.running.peerSends, peerSend{ThreadID: m.ThreadID, Title: m.Title, URL: m.URL})
	}
	// Under the same lock as the queueing: no drain can start its turn
	// before the topic is told about the message.
	s.emitLocked(m.ThreadID, 0, 0, map[string]any{"type": "peer_message", "thread_id": m.ThreadID, "route": m.Route, "peer": map[string]any{
		"source_thread_id": m.SourceThread, "source_title": m.SourceTitle, "source_url": m.SourceURL,
		"title": m.Title, "url": m.URL, "message": m.Message,
	}})
	s.mu.Unlock()
	log.Printf("zdx-go coordinator: thread %s: queued a message from orchestrator %s", m.ThreadID, sender)
	if start {
		go s.drainThread(s.ctx, m.ThreadID)
	}
	return nil
}

// workerAnswer is the runner's answer to a thread control or a worker
// control: the output (or error), each worker it changed, the effects to
// apply, the worker events to send, and the next prompt id.
type workerAnswer struct {
	Reply   string          `json:"reply"`
	Message string          `json:"message"`
	Code    *string         `json:"code"`
	Output  json.RawMessage `json:"output"`
	Worker  json.RawMessage `json:"worker"`
	Error   *struct {
		Message string  `json:"message"`
		Code    *string `json:"code"`
	} `json:"error"`
	NextPromptID uint64 `json:"next_prompt_id"`
	Workers      []struct {
		ThreadID string            `json:"thread_id"`
		Owner    string            `json:"owner_thread_id"`
		Root     string            `json:"root"`
		Status   string            `json:"status"`
		Queue    []queuedPrompt    `json:"queue"`
		Steers   []json.RawMessage `json:"steers"`
	} `json:"workers"`
	Effects []workerEffect    `json:"effects"`
	Events  []json.RawMessage `json:"events"`
	Touched []string          `json:"touched"`
}

// workerEffect is one effect of a runner's answer (Rust Effect): its
// `effect` names which fields are set.
type workerEffect struct {
	Effect    string  `json:"effect"`
	ThreadID  string  `json:"thread_id"`
	Root      string  `json:"root"`
	ExecModel *string `json:"exec_model"`
	SteerID   uint64  `json:"steer_id"`
	Text      string  `json:"text"`
	Requester string  `json:"requester_thread_id"`
	// peer_message
	Title        *string `json:"title"`
	URL          *string `json:"url"`
	Route        *Route  `json:"route"`
	Message      string  `json:"message"`
	SourceThread string  `json:"source_thread_id"`
	SourceTitle  *string `json:"source_title"`
	SourceURL    *string `json:"source_url"`
}

// peer is a peer_message effect's message.
func (e workerEffect) peer() peerMessage {
	m := peerMessage{ThreadID: e.ThreadID, Title: e.Title, URL: e.URL, Route: e.Route, Text: e.Text, Message: e.Message,
		SourceThread: e.SourceThread, SourceTitle: e.SourceTitle, SourceURL: e.SourceURL}
	if e.Root != "" {
		root := e.Root
		m.Root = &root
	}
	return m
}

// applyWorkerAnswer takes each worker the runner changed as it describes
// it and applies the effects (s.mu and the worker lock held).
func (s *Server) applyWorkerAnswer(answer workerAnswer) {
	if answer.NextPromptID > 0 {
		s.workers.nextPromptID = answer.NextPromptID - 1
	}
	for _, e := range answer.Effects {
		if e.Effect == "spawn" && s.workers.byID[e.ThreadID] == nil {
			model := ""
			if e.ExecModel != nil {
				model = *e.ExecModel
			}
			s.workers.byID[e.ThreadID] = &worker{id: e.ThreadID, root: e.Root, model: model, status: "queued"}
		}
	}
	for _, c := range answer.Workers {
		w := s.workers.byID[c.ThreadID]
		if w == nil {
			continue
		}
		w.owner, w.queue, w.steers = c.Owner, c.Queue, c.Steers
		// A running prompt's status is this coordinator's own.
		if !(w.status == "running" && c.Status == "running") {
			w.status = c.Status
		}
	}
	for _, id := range answer.Touched {
		if w := s.workers.byID[id]; w != nil {
			s.touchWorker(w)
		}
	}
	for _, e := range answer.Effects {
		w := s.workers.byID[e.ThreadID]
		if w == nil {
			continue
		}
		switch e.Effect {
		case "stop":
			// Before its process started, the prompt then never starts.
			w.cancelling = true
			if w.run != nil {
				w.run.open = false
			}
			if w.stop != nil {
				w.stop()
			}
		case "steer_pending":
			if w.run != nil {
				w.run.pending = append(w.run.pending, pendingSteer{id: e.SteerID, text: e.Text, requester: e.Requester})
			}
		case "close_steer":
			if w.run != nil {
				w.run.open = false
			}
		}
	}
}

// startWorkers starts a prompt loop for each worker with waiting prompts
// and none running, unless the server is stopping (s.mu held).
func (s *Server) startWorkers() {
	if s.ctx.Err() != nil {
		return
	}
	for _, w := range s.workers.byID {
		if len(w.queue) > 0 && !w.running {
			w.running = true
			s.workers.wg.Add(1)
			go s.runWorker(w)
		}
	}
}

// workerControl answers the bot's cancel_worker and enqueue_from_topic
// (action cancel or enqueue_from_topic) as the engine service's worker
// manager does: the runner decides with this coordinator's workers as they
// are (`thread-op` `coordinator_worker_control`), and its answer is
// applied, as for a thread control. The reply is the engine socket's
// `worker` reply or its error.
func (s *Server) workerControl(action, workerID, prompt string) map[string]any {
	s.workers.ctl.Lock()
	defer s.workers.ctl.Unlock()
	s.mu.Lock()
	workers, cancelling, mirrors := s.plannedWorkers()
	next := s.workers.nextPromptID + 1
	s.mu.Unlock()
	line, _ := json.Marshal(map[string]any{"op": "coordinator_worker_control", "action": action, "worker_thread_id": workerID,
		"prompt": prompt, "workers": workers, "cancelling": cancelling, "mirrors": mirrors, "next_prompt_id": next})
	reply, err := s.runWorkerOp(context.Background(), line)
	if err != nil {
		return errorReply("internal", "%v", err)
	}
	var answer workerAnswer
	if json.Unmarshal(reply, &answer) != nil || answer.Reply != "worker_control" {
		code := "internal"
		if answer.Code != nil {
			code = *answer.Code
		}
		return errorReply(code, "the runner did not run the worker control: %s", answer.Message)
	}
	s.mu.Lock()
	if s.ctx.Err() != nil {
		// Stopping: the workers are being stopped, so nothing is applied.
		s.mu.Unlock()
		return errorReply("internal", "the coordinator is stopping")
	}
	s.applyWorkerAnswer(answer)
	s.startWorkers()
	var out map[string]any
	if answer.Error != nil {
		// The engine service's refusal: the message, and a code only when
		// the error has one.
		out = map[string]any{"reply": "error", "message": answer.Error.Message}
		if answer.Error.Code != nil {
			out["code"] = *answer.Error.Code
		}
	} else {
		// The worker as it is now, the answer applied.
		var worker any
		if w := s.workers.byID[workerID]; w != nil {
			worker = w.snapshot(s.workers.mirrors[w.id])
		}
		out = map[string]any{"reply": "worker", "worker": worker}
	}
	s.mu.Unlock()
	for _, ev := range answer.Events {
		s.workerEvent(ev)
	}
	return out
}

// readMirrors reads the workers' legacy mirror topics, as the engine
// service does when it starts. It is a worker request (`--worker-exec`):
// Prepare's check that the runner can serve this coordinator.
func (s *Server) readMirrors(ctx context.Context) (map[string]*workerMirror, error) {
	reply, err := s.runWorkerOp(ctx, []byte(`{"op":"coordinator_worker_mirrors"}`))
	if err != nil {
		return nil, err
	}
	var answer struct {
		Reply   string `json:"reply"`
		Message string `json:"message"`
		Mirrors []struct {
			Worker string          `json:"worker_thread_id"`
			URL    *string         `json:"mirror_url"`
			Mirror json.RawMessage `json:"mirror"`
		} `json:"mirrors"`
	}
	if json.Unmarshal(reply, &answer) != nil || answer.Reply != "worker_mirrors" {
		return nil, fmt.Errorf("its answer to the worker mirror topics cannot be read: %s %s", answer.Message, reply)
	}
	out := map[string]*workerMirror{}
	for _, m := range answer.Mirrors {
		out[m.Worker] = &workerMirror{mirror: m.Mirror, url: m.URL}
	}
	return out, nil
}

// runWorker runs w's prompts in order until its queue is empty.
func (s *Server) runWorker(w *worker) {
	defer s.workers.wg.Done()
	for {
		s.workers.ctl.Lock()
		s.mu.Lock()
		if len(w.queue) == 0 || s.ctx.Err() != nil {
			w.running = false
			s.mu.Unlock()
			s.workers.ctl.Unlock()
			return
		}
		p := w.queue[0]
		w.queue = w.queue[1:]
		w.status = "running"
		w.run = s.newRunSteer(w.id)
		w.tools, w.lastActivity, w.turnStarted, w.requester = nil, time.Time{}, time.Now(), p.Requester
		s.touchWorker(w)
		s.mu.Unlock()
		s.workers.ctl.Unlock()
		res := s.execWorker(w, p)
		text, err := res.text, res.err
		s.workers.ctl.Lock()
		s.mu.Lock()
		peer := s.workers.peerPrompts[p.ID]
		delete(s.workers.peerPrompts, p.ID)
		if w.run != nil {
			for _, st := range w.run.pending {
				if res.injected[strconv.FormatUint(st.id, 10)] && s.workers.peerSteers[st.id] {
					peer = true
				}
			}
		}
		steers := s.settleWorkerSteers(w, res, w.cancelling)
		status := "completed"
		switch {
		case err != nil && w.cancelling:
			status = "cancelled"
		case err != nil:
			status = "failed"
		}
		if err != nil {
			msg := err.Error()
			w.lastError = &msg
		} else {
			w.latestFinal, w.lastError = &text, nil
		}
		w.status, w.stop, w.cancelling = status, nil, false
		w.tools, w.lastActivity, w.turnStarted, w.requester = nil, time.Time{}, time.Time{}, ""
		s.touchWorker(w)
		if w.run != nil {
			_ = os.Remove(w.run.path)
			w.run = nil
		}
		completion := completionEvent(w.id, p.Requester, status, text, err, steers, s.workers.mirrors[w.id])
		// A self-owned worker (re-attached from its mirror topic) reports
		// to no orchestrator: its result is only posted in the topic.
		review := p.Requester != w.id
		// Not settled until the result is out (and, reviewed, queued).
		s.workers.updating[p.Requester]++
		s.mu.Unlock()
		// The notice of a result goes out before the turn that reviews it,
		// and after the prompt's every activity (Rust handle_worker_event).
		s.workerEvent(completion)
		s.workers.ctl.Unlock()
		if review {
			s.queueWorkerUpdate(w, p.Requester, completion, peer)
		} else {
			s.mu.Lock()
			s.workers.updating[p.Requester]--
			s.mu.Unlock()
			s.emitSettled(p.Requester)
		}
	}
}

// completionEvent is a finished prompt's `completed` worker event (Rust
// WorkerEvent::Completed: the CompletionEvent fields inline), which is also
// the event its update text is written from.
func completionEvent(worker, requester, status, text string, runErr error, steers []json.RawMessage, m *workerMirror) json.RawMessage {
	event := map[string]any{"kind": "completed", "owner_thread_id": requester, "worker_thread_id": worker, "status": status,
		"final_text": nil, "error": nil, "mirror_url": nil}
	if m != nil {
		event["mirror_url"] = m.url
	}
	if len(steers) > 0 {
		event["steers"] = steers
	}
	if runErr != nil {
		event["error"] = runErr.Error()
	} else {
		event["final_text"] = text
	}
	data, _ := json.Marshal(event)
	return data
}

// execResult is how one worker prompt ended: its answer or error, and the
// steer reports its child wrote.
type execResult struct {
	text     string
	err      error
	injected map[string]bool
	closed   bool
}

// execWorker runs one prompt as `zdx --root ROOT --thread ID exec` of the
// runner (activity kind worker, parent the orchestrator, `--steer-file` when the prompt takes steers), and reads
// its JSONL stdout as Rust does (run_child_streaming): the turn's answer,
// the steers it added (user_message_injected), and its closing steer
// marker.
func (s *Server) execWorker(w *worker, p queuedPrompt) execResult {
	fail := func(err error) execResult { return execResult{err: err} }
	f, err := os.CreateTemp("", "zdx-worker-prompt-*.md")
	if err != nil {
		return fail(err)
	}
	defer os.Remove(f.Name())
	_, werr := f.WriteString(p.Text)
	if cerr := f.Close(); werr == nil {
		werr = cerr
	}
	if werr != nil {
		return fail(werr)
	}
	args := []string{"--root", w.root, "--thread", w.id, "exec", "--prompt-file", f.Name()}
	s.mu.Lock()
	if w.run != nil {
		args = append(args, "--steer-file", w.run.path)
	}
	s.mu.Unlock()
	if w.model != "" {
		args = append(args, "-m", w.model)
	}
	// The parent is the thread that queued this prompt, as in Rust (its
	// owner may be another thread by now).
	args = append(args, "--activity-kind", "worker", "--activity-parent-thread-id", p.Requester, "--worker-exec", strconv.Itoa(WorkerExec))
	cmd := exec.Command(s.Runner, args...)
	cmd.Dir = w.root
	cmd.Env = runnerEnv(Turn{Home: s.Home, Env: s.Env})
	stderr := &tail{}
	cmd.Stderr = stderr
	prepare(cmd)
	// Checked under the lock stopWorkers takes: a stop either sees this
	// process's stop function, or this sees the stop.
	s.mu.Lock()
	if w.cancelling {
		s.mu.Unlock()
		return fail(fmt.Errorf("cancelled"))
	}
	if s.ctx.Err() != nil {
		s.mu.Unlock()
		return fail(fmt.Errorf("the coordinator is stopping"))
	}
	stdout, err := cmd.StdoutPipe()
	if err != nil {
		s.mu.Unlock()
		return fail(err)
	}
	if err := cmd.Start(); err != nil {
		s.mu.Unlock()
		return fail(err)
	}
	w.stop = func() { kill(cmd) }
	s.mu.Unlock()
	log.Printf("zdx-go coordinator: worker %s of thread %s runs (pid %d, %s)", w.id, p.Requester, cmd.Process.Pid, s.Runner)
	res := execResult{injected: map[string]bool{}}
	var turn *struct {
		Status struct {
			Status  string `json:"status"`
			Message string `json:"message"`
		} `json:"status"`
		FinalText string `json:"final_text"`
	}
	// Read as it comes: each activity goes out while the prompt runs, all
	// of them before its completed event.
	r := bufio.NewReader(stdout)
	for {
		raw, readErr := r.ReadBytes('\n')
		line := strings.TrimSpace(string(raw))
		switch {
		case line == "":
		case line == steerClosedLine:
			res.closed = true
		default:
			var ev struct {
				Type   string `json:"type"`
				ID     string `json:"id"`
				Status struct {
					Status  string `json:"status"`
					Message string `json:"message"`
				} `json:"status"`
				FinalText string          `json:"final_text"`
				Activity  json.RawMessage `json:"activity"`
			}
			if json.Unmarshal([]byte(line), &ev) != nil {
				break
			}
			switch ev.Type {
			case "worker_activity":
				// Under the worker lock, as a thread control's events: a
				// steer's prompted goes out before activity it causes.
				s.workers.ctl.Lock()
				s.mu.Lock()
				w.recordActivity(ev.Activity)
				s.mu.Unlock()
				event, _ := json.Marshal(map[string]any{"kind": "activity", "worker_thread_id": w.id, "activity": ev.Activity})
				s.workerEvent(event)
				s.workers.ctl.Unlock()
			case "user_message_injected":
				res.injected[ev.ID] = true
				s.mu.Lock()
				if w.run != nil {
					if w.run.injected == nil {
						w.run.injected = map[string]bool{}
					}
					w.run.injected[ev.ID] = true
				}
				s.mu.Unlock()
			case "turn_finished":
				t := ev
				turn = &struct {
					Status struct {
						Status  string `json:"status"`
						Message string `json:"message"`
					} `json:"status"`
					FinalText string `json:"final_text"`
				}{Status: t.Status, FinalText: t.FinalText}
			}
		}
		if readErr != nil {
			break
		}
	}
	waitErr := cmd.Wait()
	switch {
	case turn != nil && turn.Status.Status == "failed":
		res.err = fmt.Errorf("Subagent turn failed: %s", turn.Status.Message)
	case waitErr != nil:
		if msg := stderr.lines(8); msg != "" {
			res.err = fmt.Errorf("Subagent failed: %s", msg)
		} else {
			res.err = fmt.Errorf("Subagent failed: %v", waitErr)
		}
	case turn == nil || strings.TrimSpace(turn.FinalText) == "":
		res.err = fmt.Errorf("Subagent returned empty output")
	default:
		res.text = turn.FinalText
	}
	return res
}

// steerClosedLine is the line `zdx exec --steer-file` writes once every
// steer report is out (Rust STEER_CLOSED_LINE).
const steerClosedLine = `{"type":"steer_closed"}`

// newRunSteer is a prompt's steering: a new steer file under
// $ZDX_HOME/run/steer (the runner creates it on the first steer), or nil
// when that directory cannot be made (the prompt then takes no steers).
func (s *Server) newRunSteer(workerID string) *runSteer {
	dir := filepath.Join(s.Home, "run", "steer")
	if err := os.MkdirAll(dir, 0o700); err != nil {
		log.Printf("zdx-go coordinator: worker %s takes no steers: %v", workerID, err)
		return nil
	}
	name, err := newID()
	if err != nil {
		return nil
	}
	return &runSteer{path: filepath.Join(dir, workerID+"-"+name+".jsonl"), open: true}
}

// settleWorkerSteers ends the steers of w's prompt that just ended (s.mu held),
// as the engine service settles a local worker's (`settle_steers`): a
// steer the child added is injected; else a cancel dropped it; else, when
// the child closed its reports, it is queued as the next prompt
// (turn_ended), behind the ones already waiting; else whether it was read
// is unknown, and it is not sent again. Returns the receipts.
func (s *Server) settleWorkerSteers(w *worker, res execResult, cancelled bool) []json.RawMessage {
	if w.run == nil {
		return nil
	}
	var out []json.RawMessage
	for _, st := range w.run.pending {
		var r json.RawMessage
		switch {
		case res.injected[strconv.FormatUint(st.id, 10)]:
			r = receipt(st.id, "injected", nil, "")
		case cancelled:
			r = receipt(st.id, "discarded", nil, "")
		case res.closed:
			s.workers.nextPromptID++
			id := s.workers.nextPromptID
			steerID := st.id
			w.queue = append(w.queue, queuedPrompt{ID: id, Text: st.text, Requester: st.requester, SteerID: &steerID})
			if s.workers.peerSteers[st.id] {
				markPeer(&s.workers.peerPrompts, id)
			}
			r = receipt(st.id, "queued", &id, "turn_ended")
		default:
			r = receipt(st.id, "uncertain", nil, "")
		}
		w.recordReceipt(r)
		out = append(out, r)
		delete(s.workers.peerSteers, st.id)
	}
	if len(out) > 0 {
		log.Printf("zdx-go coordinator: worker %s: settled %d steers (closed %t, cancelled %t)", w.id, len(out), res.closed, cancelled)
	}
	return out
}

// queueWorkerUpdate delivers a finished prompt's `[worker update]` (Rust's
// text, from its completed event) to the orchestrator thread that queued
// it, as the engine service's queue_worker_update does: with
// update_delivery = "steer", into that thread's running turn when it still
// takes steers (source worker_update); otherwise queued, routed to the
// owner's route and held for the renderer, and batched with the results
// waiting beside it.
func (s *Server) queueWorkerUpdate(w *worker, owner string, completion json.RawMessage, peer bool) {
	defer func() {
		s.mu.Lock()
		s.workers.updating[owner]--
		s.mu.Unlock()
		// An update that was not queued leaves the owner settled now.
		s.emitSettled(owner)
	}()
	if s.ctx.Err() != nil {
		// A stopping coordinator stops its workers; their results are not
		// delivered.
		return
	}
	s.mu.Lock()
	th := s.threads[owner]
	var route *Route
	root := s.Root
	if th != nil {
		route = th.route
		if th.root != "" {
			root = th.root
		}
	}
	s.mu.Unlock()
	// Rust's CompletionEvent ignores the event's `kind`.
	line, _ := json.Marshal(map[string]any{"op": "coordinator_worker_update", "event": completion, "config_root": root})
	reply, err := s.runThreadOp(context.Background(), line, nil, false)
	var answer struct {
		Reply string `json:"reply"`
		Text  string `json:"text"`
	}
	if err != nil || json.Unmarshal(reply, &answer) != nil || answer.Reply != "text" || answer.Text == "" {
		log.Printf("zdx-go coordinator: worker %s: its result could not be written as an update for %s (%v %s); it is not delivered", w.id, owner, err, reply)
		return
	}
	t := Turn{Home: s.Home, Root: root, ThreadID: owner, Text: answer.Text, Client: "service", Route: route, Profile: true,
		Runner: s.Runner, Env: s.Env, HelloTimeout: s.HelloTimeout, CancelGrace: s.CancelGrace}
	t, in, err := Accept(t)
	if err != nil {
		log.Printf("zdx-go coordinator: worker %s: keep its update for %s: %v", w.id, owner, err)
		return
	}
	s.mu.Lock()
	th = s.threads[owner]
	if th == nil {
		th = &threadState{}
		s.threads[owner] = th
	}
	s.nextID++
	q := &queued{id: s.nextID, turn: t, input: in, kind: "worker_update", peer: peer}
	if s.updateDelivery == "steer" && s.admitSteer(th, q) {
		s.mu.Unlock()
		log.Printf("zdx-go coordinator: thread %s: worker %s's update %d steered into the running turn", owner, w.id, q.id)
		return
	}
	th.queue = append(th.queue, q)
	start := th.running == nil && th.held == nil
	s.mu.Unlock()
	if start {
		go s.drainThread(s.ctx, owner)
	}
}

// stopWorkers stops every worker process (the coordinator is stopping).
func (s *Server) stopWorkers() {
	s.mu.Lock()
	for _, w := range s.workers.byID {
		w.queue = nil
		if w.stop != nil {
			w.stop()
		}
		if w.status == "queued" {
			w.status = "cancelled"
		}
	}
	s.mu.Unlock()
}

// openProfileThread has the runner open t's persistent-profile thread
// (create it when it does not exist) and keeps the profile the runner
// names for status; the error reply to send, or nil.
func (s *Server) openProfileThread(t Turn, profile, model *string) map[string]any {
	req := map[string]any{"op": "coordinator_open_profile_thread", "thread_id": t.ThreadID, "root": t.Root}
	if profile != nil {
		req["profile"] = *profile
	}
	if model != nil {
		req["model"] = *model
	}
	line, _ := json.Marshal(req)
	opened, refusal := s.threadOpened(line)
	if refusal == nil && opened != "" {
		s.setProfile(t.ThreadID, opened)
	}
	return refusal
}

// setProfile records threadID's persistent profile for status.
func (s *Server) setProfile(threadID, profile string) {
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.profiles == nil {
		s.profiles = map[string]string{}
	}
	s.profiles[threadID] = profile
}

// threadOpened has the runner answer a thread-opening line: the profile
// the runner names for an opened profile thread ("" for an ordinary one,
// or a runner that names none), and the error reply to send, or nil.
func (s *Server) threadOpened(line []byte) (string, map[string]any) {
	reply, err := s.runThreadOp(context.Background(), line, nil, false)
	if err != nil {
		return "", errorReply("internal", "%v", err)
	}
	var answer struct {
		Reply   string  `json:"reply"`
		Message string  `json:"message"`
		Code    *string `json:"code"`
		Profile string  `json:"profile"`
	}
	if json.Unmarshal(reply, &answer) != nil {
		return "", errorReply("internal", "the runner's answer cannot be read")
	}
	if answer.Reply != "thread_opened" {
		// Relayed as the runner answered it: its refusal, its code or none.
		out := map[string]any{"reply": "error", "message": answer.Message, "code": nil}
		if answer.Code != nil {
			out["code"] = *answer.Code
		}
		return "", out
	}
	return answer.Profile, nil
}
