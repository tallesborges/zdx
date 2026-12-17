//go:build unix

package coordinator

import (
	"bufio"
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"log"
	"net"
	"os"
	"os/exec"
	"path/filepath"
	"slices"
	"strconv"
	"strings"
	"sync"
	"syscall"
	"time"
)

// Capabilities this server reports in `status`. A client checks a
// capability before it uses an operation, so everything it does not list
// (other views, generate, reruns, workers, …) is never sent; an operation
// sent anyway gets an `invalid` error that names it. `catalog`
// (`reopen_thread` is its reopen kind), `update_thread`, the thread views,
// `thread_root`, `resolve_thread`, `compose_user_text`, `reply_parts`,
// `set_chat_model`, `topic_start`, `btw_seed`, `generate`, the delete of a
// `reset_thread` (after this server's own check, resetThread), and the
// write of a `record_delivery` are answered by the runner (`zdx engine
// thread-op`), with the engine service's own functions; holds and their
// tokens (`hold_tokens`) are this server's (holds.go). `touched_workers` is
// turn_ended's list of the workers a turn created or messaged;
// `worker_mirror_route` the mirror topic in a worker's snapshot
// (workers.go). `generate_images` is `generate`'s `images` (a handoff's or
// drafted prompt's images for the helper model), which the pinned runner of
// the same build reads.
var Capabilities = []string{
	"ordinary_submit", "chat_submit", "zdit_submit", "subscribe_thread", "rerun",
	"catalog", "update_thread", "reopen_thread", "thread_views", "thread_context",
	"resolve_thread", "compose_user_text", "reply_parts", "record_delivery", "hold_tokens",
	"touched_workers", "worker_mirror_route",
	"prepare_image", "transcribe_audio",
	"reset_thread", "set_chat_model", "topic_start", "btw_seed", "thread_root", "generate", "generate_images",
	"artifact_views", "monitor_views", "feedback_submit", "secret_relay",
}

// runnerOps are the operations the runner answers as they are: catalogs
// and thread metadata, and the media operations (an incoming image made
// ready for a turn, an incoming audio file transcribed with the chat
// root's config), the chat's
// default model written to its workspace config, a seeded topic's start
// and the `/btw` seed, the thread a Git route means (`thread_root`), and
// helper text (`generate`: titles, recaps, handoffs, drafted prompts, from
// the chat root's helper models), with the engine service's own functions.
var runnerOps = map[string]bool{"catalog": true, "update_thread": true, "resolve_thread": true, "compose_user_text": true, "reply_parts": true,
	"prepare_image": true, "transcribe_audio": true,
	"set_chat_model": true, "topic_start": true, "btw_seed": true, "thread_root": true, "generate": true}

// TranscribeTimeout bounds a transcribe_audio (a provider call that can
// take minutes, as the bot's client allows).
const TranscribeTimeout = 5 * time.Minute

// HelperTimeout bounds a generate, as the bot's client does: the runner's
// helpers have their own, shorter limits (a title tries two models for up
// to a minute each; a handoff or a drafted prompt up to two minutes), so
// this only stops a runner that never answers. A client that goes away
// does not stop it (the engine service finishes it and drops the answer).
const HelperTimeout = 5 * time.Minute

// longOps are the runner-answered operations bounded by their own timeout
// instead of ThreadOpTimeout.
var longOps = map[string]time.Duration{"transcribe_audio": TranscribeTimeout, "generate": HelperTimeout,
	"artifact_canonical": CanonicalTimeout}

// CanonicalTimeout bounds an artifact_canonical, its wait for an image read
// slot included, as the bot's client does (shared protocol
// CanonicalTimeout: Rust's normalization waits up to a minute for a slot).
const CanonicalTimeout = 2 * time.Minute

// threadViews are the views of the thread_views capability.
var threadViews = map[string]bool{"threads_list": true, "thread_view": true, "thread_trajectory": true, "thread_workers": true, "thread_context": true}

// liveWorkerViews are the catalog and the thread views built with this
// server's live workers (their status, queue, error, the list rollups, an
// orchestrator's card, and which threads are managed workers), passed to the
// runner with the request.
var liveWorkerViews = map[string]bool{"catalog": true, "threads_list": true, "thread_view": true, "thread_workers": true}

// ThreadOpTimeout bounds one runner-answered catalog or update_thread.
const ThreadOpTimeout = 30 * time.Second

// MaxQueued bounds the inputs one thread waits with behind its running
// turn; a submit past it is refused with `busy`.
const MaxQueued = 8

// requestLimit bounds one request line, as the engine service's
// MAX_REQUEST_BYTES does (a submit carries its inline images).
const requestLimit = 64 << 20

// Server is a long-running coordinator: it serves the engine socket of a
// ZDX home for ordinary chat and zdit turns, and runs each turn through
// the pinned runner (Run). Turns of one thread run one at a time, in
// submit order; different threads run at the same time.
type Server struct {
	Home   string
	Runner string
	// Root is the views root: thread views are built for it (`zdx-go
	// coordinator --root`). Empty is the ZDX home's parent working
	// directory at Serve.
	Root string
	// Env is the runners' environment; nil is this process's.
	Env          []string
	HelloTimeout time.Duration
	CancelGrace  time.Duration

	mu      sync.Mutex
	nextID  uint64
	threads map[string]*threadState
	// profiles are the persistent profiles of the threads this server
	// opened as profile threads (the runner names it in its answer) or
	// gave one (`update_thread`), by thread id; `status` reports them.
	profiles map[string]string
	subs     map[*subscriber]struct{}
	// draining are runners whose turn is saved and who still wait for
	// their background commands; they hold no lease.
	draining map[chan struct{}]func()
	// changed is closed (and replaced) when a hold or a subscription
	// changes, so a held thread looks at its hold again.
	changed chan struct{}
	// ctx is Serve's: queued worker updates run under it.
	ctx     context.Context
	workers workerState
	// startup runs the reconciliation of inputs stopped coordinators left
	// (startup.go).
	startup sync.WaitGroup
	// feedback is the feedback_submit gate (feedback.go), under mu.
	feedback feedbackGate
	// views: what the artifact and monitor views keep in process
	// (views.go).
	views viewState
	// prepared is set by Prepare: the workers' mirror topics its check
	// read.
	prepared map[string]*workerMirror
	// updateDelivery is the root config's `[workers] update_delivery`
	// (steer or queue), read when the server starts, as the engine service
	// reads it.
	updateDelivery string
	// secrets: the secret relay's pending requests (secrets.go), under mu.
	secrets secretState
}

// readUpdateDelivery is the root config's `[workers] update_delivery`, as
// the runner reads it (`coordinator_service_config`).
func (s *Server) readUpdateDelivery(ctx context.Context) (string, error) {
	line, _ := json.Marshal(map[string]any{"op": "coordinator_service_config", "root": s.Root})
	reply, err := s.runThreadOp(ctx, line, nil, false)
	if err != nil {
		return "", err
	}
	var answer struct {
		Reply          string `json:"reply"`
		Message        string `json:"message"`
		UpdateDelivery string `json:"update_delivery"`
	}
	if json.Unmarshal(reply, &answer) != nil || answer.Reply != "service_config" {
		return "", fmt.Errorf("its answer cannot be read: %s %s", answer.Message, reply)
	}
	switch answer.UpdateDelivery {
	case "steer", "queue":
		return answer.UpdateDelivery, nil
	}
	return "", fmt.Errorf("update_delivery %q is unknown", answer.UpdateDelivery)
}

// Prepare pins the runner and checks that it can serve this coordinator,
// before anything is served or written (Serve calls it when the caller
// did not). The runner path is resolved once, through every symlink, and
// that file is the runner for the life of this server: an install that
// later points the path (a `current` link of versioned generations) at
// another build changes nothing here; a server started after it gets that
// build. The check is a worker request (child protocol and worker exec
// contract) the runner must answer; a runner that is missing, is not
// executable, or does not answer is an error, and nothing is served or
// reconciled (a runner that started may have written its own log).
func (s *Server) Prepare(ctx context.Context) error {
	if s.Root == "" {
		if wd, err := os.Getwd(); err == nil {
			s.Root = wd
		}
	}
	given := s.Runner
	resolved, err := filepath.EvalSymlinks(given)
	if err != nil {
		return fmt.Errorf("the runner %s cannot be resolved: %w", given, err)
	}
	if resolved, err = filepath.Abs(resolved); err != nil {
		return err
	}
	if err := runnable(resolved); err != nil {
		return err
	}
	s.Runner = resolved
	mirrors, err := s.readMirrors(ctx)
	if err != nil {
		s.Runner = given
		return fmt.Errorf("the runner %s cannot serve this coordinator (child protocol %d, worker exec %d): %w", resolved, Protocol, WorkerExec, err)
	}
	if err := s.checkRunnerOps(ctx); err != nil {
		s.Runner = given
		return fmt.Errorf("the runner %s cannot answer this coordinator's operations: %w", resolved, err)
	}
	delivery, err := s.readUpdateDelivery(ctx)
	if err != nil {
		s.Runner = given
		return fmt.Errorf("the runner %s cannot read the service settings: %w", resolved, err)
	}
	s.updateDelivery = delivery
	s.prepared = mirrors
	if resolved != given {
		log.Printf("zdx-go coordinator: runner %s pinned as %s", given, resolved)
	}
	return nil
}

// relayedOps are the engine-service operations this server has the
// runner answer: runnerOps, the thread, artifact, and monitor views, the delete of a
// reset_thread, and the write of a record_delivery.
func relayedOps() []string {
	ops := []string{"reset_thread", "record_delivery", "coordinator_feedback_prepare", "coordinator_feedback_mark",
		"coordinator_open_ordinary_thread", "coordinator_last_user_message", "coordinator_service_config"}
	for op := range runnerOps {
		ops = append(ops, op)
	}
	for _, views := range []map[string]bool{threadViews, artifactViews, monitorViews} {
		for op := range views {
			ops = append(ops, op)
		}
	}
	slices.Sort(ops)
	return ops
}

// checkRunnerOps refuses a runner that does not answer every operation
// this server relays to it: clients gate every operation on Capabilities,
// so none may be one the pinned runner refuses. The runner lists what it
// answers (`coordinator_runner_ops`: no model call, no write); a build
// from before the list refuses the request.
func (s *Server) checkRunnerOps(ctx context.Context) error {
	reply, err := s.runThreadOp(ctx, []byte(`{"op":"coordinator_runner_ops"}`), nil, false)
	if err != nil {
		return err
	}
	var answer struct {
		Reply   string   `json:"reply"`
		Message string   `json:"message"`
		Ops     []string `json:"ops"`
	}
	if json.Unmarshal(reply, &answer) != nil || answer.Reply != "runner_ops" {
		return fmt.Errorf("it does not list the operations it answers: %s", answer.Message)
	}
	var missing []string
	for _, op := range relayedOps() {
		if !slices.Contains(answer.Ops, op) {
			missing = append(missing, op)
		}
	}
	if len(missing) > 0 {
		return fmt.Errorf("it does not answer %s", strings.Join(missing, ", "))
	}
	return nil
}

type threadState struct {
	queue   []*queued
	running *running
	// held is the delivery hold of the thread's last turn: the thread runs
	// nothing else until it ends (holds.go).
	held *hold
	// route is the Telegram route the last routed submit gave the thread.
	route *Route
	// root is the config root its last submit gave it.
	root string
	// draining: a drainThread runs this thread's queue (one at a time, so
	// a turn never starts before the last one's lease is closed).
	draining bool
	// reconciling: inputs a stopped coordinator left are being settled
	// (startup.go); the queue waits.
	reconciling bool
	// exclusive: a reset_thread deletes the thread's history
	// (resetThread), or an update_thread makes it a persistent profile
	// (updateThread); the queue waits.
	exclusive bool
	// ordinary: the thread's last submit here was an ordinary one; it
	// cannot take a profile (as the engine service's entry.ordinary).
	ordinary bool
	// lease is the thread's run lease while this server has work for it,
	// as the engine service holds it: taken when the first input is
	// accepted (another run holding it refuses the submit with
	// `conflict`), or by the drain for work queued without one (worker
	// updates, inputs kept through a reset or a startup reconcile, which
	// wait for it); passed to every turn and delivery hold, and closed
	// once the queue is empty.
	lease *os.File
	// leaseWrites counts record_delivery writes that pass lease to the
	// runner: the lease stays held until the last one ends, even when the
	// hold ends meanwhile.
	leaseWrites int
	// feedback counts Mini App feedback being queued for the thread (from
	// its queued marker to its input): the thread is not settled, so no
	// client sees it idle while the turn is about to be queued.
	feedback int
}

type queued struct {
	id    uint64
	turn  Turn
	input Input
	// follow streams this input's turn to the submitting connection.
	follow *subscriber
	// holder delivers a routed turn's reply: the follower that submitted it.
	holder *holderRef
	// kind is the turn kind: user, worker_update, or peer_message (another
	// orchestrator's Send_Orchestrator_Message).
	kind string
	// peer: the input came from another orchestrator, or is the result of
	// worker work such a turn caused. A turn with such input cannot message
	// orchestrators (Rust peers::TurnOrigin), so no loop forms.
	peer bool
	// authored is what the user wrote or said in a user input (the
	// submit's authored_text), never the composed text around it.
	authored string
}

type running struct {
	turnID  uint64
	inputID uint64
	// batch are the inputs of a batched worker_update turn after the
	// first (inputID): worker results that waited together.
	batch  []uint64
	cancel context.CancelFunc
	// cancelled: a cancel stopped the turn; its unread user steers are
	// dropped, its unread worker results queued again.
	cancelled bool
	// dropSteers: a cancel that cleared the queue; every unread steer,
	// worker results included, is dropped (Rust drop_steers).
	dropSteers bool
	// steerOpen: the turn takes steers (until it is cancelled or its
	// runner reported its outcome).
	steerOpen     bool
	steerPath     string
	steerSeq      uint64
	pendingSteers [][]byte
	steers        []*steer
	// peer: an input of the turn (first, batched, or steered) is peer
	// caused (queued.peer). userTexts are the user's own messages in it,
	// submitted or steered: the only text that can name an orchestrator
	// for Send_Orchestrator_Message.
	peer      bool
	userTexts []string
	// peerSends are the orchestrators the turn queued a message for
	// (turn_ended.peer_messages), in call order.
	peerSends []peerSend
}

// peerSend is one message a turn queued for another orchestrator, as the
// sender's reply links it.
type peerSend struct {
	ThreadID string  `json:"thread_id"`
	Title    *string `json:"title"`
	URL      *string `json:"url"`
}

// turnOrigin is the running turn's origin for a thread control (Rust
// peers::TurnOrigin; s.mu held): no running turn reports peer.
func (s *Server) turnOrigin(threadID string) map[string]any {
	th := s.threads[threadID]
	if th == nil || th.running == nil {
		return map[string]any{"peer": true, "user_texts": []string{}}
	}
	texts := append([]string{}, th.running.userTexts...)
	return map[string]any{"peer": th.running.peer, "user_texts": texts, "route": th.route}
}

// subscriber gets the events of one thread (thread != ""), one turn
// (input != 0), or every thread (renderer). token names its holds.
type subscriber struct {
	thread string
	input  uint64
	turn   uint64
	// untilSettled: a follow=settled follower. Once its turn ended it
	// gets every event of its thread (thread set) until the thread
	// settles, then closes (emitSettled).
	untilSettled bool
	// turnOver: its turn ended (untilSettled followers only).
	turnOver bool
	renderer bool
	replay   bool
	token    string
	out      chan []byte
	done     chan struct{}
	once     sync.Once
}

func (s *subscriber) close() { s.once.Do(func() { close(s.done) }) }

// errorReply is the engine socket's error line.
func errorReply(code, format string, args ...any) map[string]any {
	return map[string]any{"reply": "error", "code": code, "message": fmt.Sprintf(format, args...)}
}

// Listen takes the home's engine socket for this server. It refuses when
// an engine service (another coordinator, or an older build's Rust engine
// service) runs on the home, and writes run/engine.pid with this process,
// so such a service refuses to start while it runs. The returned stop closes the listener and
// removes both files it still owns.
func (s *Server) Listen() (net.Listener, func(), error) {
	run := filepath.Join(s.Home, "run")
	if err := os.MkdirAll(run, 0o700); err != nil {
		return nil, nil, err
	}
	lock, err := os.OpenFile(filepath.Join(run, "go-coordinator.lock"), os.O_CREATE|os.O_WRONLY, 0o600)
	if err != nil {
		return nil, nil, err
	}
	if err := syscall.Flock(int(lock.Fd()), syscall.LOCK_EX|syscall.LOCK_NB); err != nil {
		lock.Close()
		return nil, nil, errors.New("another zdx-go coordinator serves this home")
	}
	fail := func(err error) (net.Listener, func(), error) {
		lock.Close()
		return nil, nil, err
	}
	pidPath := filepath.Join(run, "engine.pid")
	if data, err := os.ReadFile(pidPath); err == nil {
		if pid, err := strconv.Atoi(strings.TrimSpace(string(data))); err == nil && pid > 0 && syscall.Kill(pid, 0) == nil {
			return fail(fmt.Errorf("an engine service runs on this home (PID %d); stop it first", pid))
		}
	}
	sock := filepath.Join(run, "engine.sock")
	if conn, err := net.DialTimeout("unix", sock, time.Second); err == nil {
		conn.Close()
		return fail(errors.New("an engine service answers on this home's socket; stop it first"))
	}
	_ = os.Remove(sock)
	if err := os.WriteFile(pidPath, []byte(strconv.Itoa(os.Getpid())), 0o600); err != nil {
		return fail(err)
	}
	ln, err := net.Listen("unix", sock)
	if err != nil {
		_ = os.Remove(pidPath)
		return fail(err)
	}
	_ = os.Chmod(sock, 0o600)
	stop := func() {
		ln.Close()
		_ = os.Remove(sock)
		if data, err := os.ReadFile(pidPath); err == nil && strings.TrimSpace(string(data)) == strconv.Itoa(os.Getpid()) {
			_ = os.Remove(pidPath)
		}
		lock.Close()
	}
	return ln, stop, nil
}

// Serve answers connections until ctx ends; then it cancels the running
// turns (each runner saves its turn interrupted) and waits for them.
func (s *Server) Serve(ctx context.Context, ln net.Listener) error {
	if s.prepared == nil {
		if err := s.Prepare(ctx); err != nil {
			return err
		}
	}
	s.mu.Lock()
	if s.threads == nil {
		s.threads = map[string]*threadState{}
		s.subs = map[*subscriber]struct{}{}
		s.draining = map[chan struct{}]func(){}
		s.changed = make(chan struct{})
		s.workers = workerState{byID: map[string]*worker{}, mirrors: s.prepared, updating: map[string]int{}}
	}
	s.ctx = ctx
	s.mu.Unlock()
	if n := len(s.prepared); n > 0 {
		log.Printf("zdx-go coordinator: %d worker mirror topics", n)
	}
	s.reconcileAtStart(ctx)
	go func() {
		<-ctx.Done()
		ln.Close()
	}()
	var conns sync.WaitGroup
	defer conns.Wait()
	for {
		conn, err := ln.Accept()
		if err != nil {
			if ctx.Err() != nil {
				s.drain()
				return nil
			}
			return err
		}
		conns.Add(1)
		go func() {
			defer conns.Done()
			s.handle(ctx, conn)
		}()
	}
}

// drain cancels every running turn and drops the queues (their inputs
// stay kept as not_started; a queued rerun's recorded input stays as it
// is: no attempt of it began), then waits for the running turns to end.
func (s *Server) drain() {
	s.stopWorkers()
	s.mu.Lock()
	for _, th := range s.threads {
		for _, q := range th.queue {
			if !q.turn.Rerun {
				keep(q.turn, q.input, StateNotStarted, "the coordinator stopped before the turn ran")
			}
			if q.follow != nil {
				q.follow.close()
			}
		}
		th.queue = nil
		if th.running != nil {
			th.running.cancel()
		}
	}
	s.mu.Unlock()
	for {
		s.mu.Lock()
		busy := false
		for _, th := range s.threads {
			busy = busy || th.running != nil
		}
		s.mu.Unlock()
		if !busy {
			break
		}
		time.Sleep(20 * time.Millisecond)
	}
	s.workers.wg.Wait()
	s.startup.Wait()
	// Runners still waiting for background commands stop with the server.
	s.mu.Lock()
	var waits []chan struct{}
	for done, stop := range s.draining {
		stop()
		waits = append(waits, done)
	}
	s.mu.Unlock()
	for _, done := range waits {
		<-done
	}
}

// detach tracks a saved turn's runner that waits for its background
// commands, until it exits.
func (s *Server) detach(stop func(), done <-chan struct{}) {
	key := make(chan struct{})
	s.mu.Lock()
	s.draining[key] = stop
	s.mu.Unlock()
	go func() {
		<-done
		s.mu.Lock()
		delete(s.draining, key)
		s.mu.Unlock()
		close(key)
	}()
}

func (s *Server) handle(ctx context.Context, conn net.Conn) {
	defer conn.Close()
	r := bufio.NewReaderSize(conn, 64<<10)
	_ = conn.SetReadDeadline(time.Now().Add(time.Minute))
	line, err := readLine(r)
	if err != nil {
		write(conn, errorReply("invalid", "read the request: %v", err))
		return
	}
	_ = conn.SetReadDeadline(time.Time{})
	var head struct {
		Op string `json:"op"`
	}
	if json.Unmarshal(line, &head) != nil || head.Op == "" {
		write(conn, errorReply("invalid", "the request is not a JSON object with an op"))
		return
	}
	switch head.Op {
	case "status":
		s.status(conn, line)
	case "submit":
		s.submit(ctx, conn, r, line)
	case "subscribe":
		s.subscribe(ctx, conn, r, line)
	case "cancel":
		s.cancelOp(conn, line)
	case "release":
		s.releaseOp(conn, line)
	case "record_delivery":
		s.recordDelivery(ctx, conn, line)
	case "workers", "worker", "cancel_worker", "enqueue_from_topic":
		s.workerOp(conn, head.Op, line)
	case "reset_thread":
		s.resetThread(ctx, conn, line)
	case "update_thread":
		s.updateThread(ctx, conn, line)
	case "feedback_submit":
		s.feedbackSubmit(ctx, conn, line)
	case "secret_request":
		s.secretRequest(ctx, conn, r, line)
	case "secret_view":
		s.secretView(conn, line)
	case "secret_answer":
		s.secretAnswer(conn, line)
	default:
		if artifactViews[head.Op] || monitorViews[head.Op] {
			opCtx := ctx
			if limit, ok := longOps[head.Op]; ok {
				var cancel context.CancelFunc
				opCtx, cancel = context.WithTimeout(context.WithValue(ctx, longOp{}, true), limit)
				defer cancel()
			}
			s.viewOp(opCtx, conn, head.Op, line)
			return
		}
		if threadViews[head.Op] || runnerOps[head.Op] {
			opCtx := ctx
			if limit, ok := longOps[head.Op]; ok {
				// Beyond ThreadOpTimeout: runThreadOpWith keeps the shorter
				// of the two deadlines, so this one is set here.
				var cancel context.CancelFunc
				opCtx, cancel = context.WithTimeout(context.WithValue(ctx, longOp{}, true), limit)
				defer cancel()
			}
			s.threadOp(opCtx, conn, line)
			return
		}
		write(conn, errorReply("invalid", "zdx-go coordinator does not serve %q (it serves status, submit, subscribe, cancel, release, record_delivery, workers, worker, cancel_worker, enqueue_from_topic, reset_thread, catalog, update_thread, resolve_thread, compose_user_text, reply_parts, the media operations, set_chat_model, topic_start, btw_seed, generate, thread_root, the secret relay, and the thread, artifact, and monitor views)", head.Op))
	}
}

// workerOp answers the bot's worker operations as the engine service does:
// `workers` (all, or one owner's: most recently touched first), `worker`
// (one, or null when not managed), and `cancel_worker` and
// `enqueue_from_topic` (workers.go workerControl).
func (s *Server) workerOp(conn net.Conn, op string, line []byte) {
	var req struct {
		Owner    *string `json:"owner_thread_id"`
		ThreadID *string `json:"thread_id"`
		Worker   *string `json:"worker_thread_id"`
		Prompt   *string `json:"prompt"`
	}
	err := json.Unmarshal(line, &req)
	// The fields the engine service requires (its request types).
	switch {
	case err != nil:
	case (op == "worker" || op == "cancel_worker") && req.ThreadID == nil:
		err = errors.New("missing field `thread_id`")
	case op == "enqueue_from_topic" && req.Worker == nil:
		err = errors.New("missing field `worker_thread_id`")
	case op == "enqueue_from_topic" && req.Prompt == nil:
		err = errors.New("missing field `prompt`")
	}
	if err != nil {
		write(conn, errorReply("invalid", "decode %s: %v", op, err))
		return
	}
	switch op {
	case "workers":
		s.mu.Lock()
		workers := s.listWorkers(req.Owner)
		s.mu.Unlock()
		write(conn, map[string]any{"reply": "workers", "workers": workers})
	case "worker":
		s.mu.Lock()
		var worker any
		if w := s.workers.byID[*req.ThreadID]; w != nil {
			worker = w.snapshot(s.workers.mirrors[w.id])
		}
		s.mu.Unlock()
		write(conn, map[string]any{"reply": "worker", "worker": worker})
	case "cancel_worker":
		write(conn, s.workerControl("cancel", *req.ThreadID, ""))
	case "enqueue_from_topic":
		write(conn, s.workerControl("enqueue_from_topic", *req.Worker, *req.Prompt))
	}
}

func readLine(r *bufio.Reader) ([]byte, error) {
	var line []byte
	for {
		chunk, isPrefix, err := r.ReadLine()
		if err != nil {
			return nil, err
		}
		line = append(line, chunk...)
		if len(line) > requestLimit {
			return nil, errors.New("the request line is too long")
		}
		if !isPrefix {
			return line, nil
		}
	}
}

func write(conn net.Conn, v any) bool {
	data, err := json.Marshal(v)
	if err != nil {
		return false
	}
	_ = conn.SetWriteDeadline(time.Now().Add(10 * time.Second))
	_, err = conn.Write(append(data, '\n'))
	return err == nil
}

func (s *Server) status(conn net.Conn, line []byte) {
	var req struct {
		ThreadID *string `json:"thread_id"`
	}
	_ = json.Unmarshal(line, &req)
	s.mu.Lock()
	threads := []map[string]any{}
	settled := true
	// settled is the whole server's (Rust settled(None)), whichever
	// thread the request names.
	for id, th := range s.threads {
		st := s.threadStatus(id, th)
		if s.ownerBusy(id) {
			st["settled"] = false
		}
		settled = settled && st["settled"] == true
		if req.ThreadID != nil && *req.ThreadID != id {
			continue
		}
		st["workers"] = s.ownerWorkers(id)
		threads = append(threads, st)
	}
	if req.ThreadID != nil && len(threads) == 0 {
		st := s.threadStatus(*req.ThreadID, &threadState{})
		st["workers"] = s.ownerWorkers(*req.ThreadID)
		if s.ownerBusy(*req.ThreadID) {
			st["settled"] = false
		}
		threads = append(threads, st)
	}
	// No worker runs or waits anywhere, and no result is still being
	// queued (Rust all_idle), a self-owned one included.
	settled = settled && !s.workersBusy()
	s.mu.Unlock()
	write(conn, map[string]any{"reply": "status", "report": map[string]any{
		"protocol": 2, "capabilities": Capabilities, "settled": settled, "threads": threads, "views_root": s.Root,
	}})
}

// threadStatus is one thread's status (s.mu held). Its profile is the one
// this server knows (profiles), else null: an ordinary thread, or a profile
// thread it has not opened since it started.
func (s *Server) threadStatus(id string, th *threadState) map[string]any {
	state, turn := "idle", any(nil)
	switch {
	case th.running != nil:
		state, turn = "running", th.running.turnID
	case th.held != nil:
		state = "delivering"
	case len(th.queue) > 0:
		state = "queued"
	}
	var route any
	if th.route != nil {
		route = th.route
	}
	var profile any
	if name, ok := s.profiles[id]; ok {
		profile = name
	}
	return map[string]any{
		"thread_id": id, "profile": profile, "state": state, "running_turn": turn,
		"queued_inputs": len(th.queue), "route": route, "settled": th.running == nil && th.held == nil && len(th.queue) == 0 && !th.reconciling && !th.exclusive && th.feedback == 0, "workers": []any{},
	}
}

type submitRequest struct {
	ThreadID *string `json:"thread_id"`
	Root     string  `json:"root"`
	Ordinary bool    `json:"ordinary"`
	Chat     bool    `json:"chat"`
	Zdit     bool    `json:"zdit"`
	Rerun    bool    `json:"rerun"`
	Profile  *string `json:"profile"`
	Model    *string `json:"model"`
	Route    *Route  `json:"route"`
	Replay   bool    `json:"replay"`
	Text     string  `json:"text"`
	// AuthoredText is the part of Text the user wrote or said (the
	// gateway's; nil for every other client). Only it can name an
	// orchestrator for Send_Orchestrator_Message.
	AuthoredText *string           `json:"authored_text"`
	Images       []json.RawMessage `json:"images"`
	Follow       string            `json:"follow"`
	Delivery     string            `json:"delivery"`
	Selection    json.RawMessage   `json:"selections"`
}

// badImage says why an inline image is not one the runner takes (Rust
// InputImage: a mime_type and base64 data, both strings), or "".
func badImage(images []json.RawMessage) string {
	for i, raw := range images {
		var img struct {
			MimeType *string `json:"mime_type"`
			Data     *string `json:"data"`
		}
		if json.Unmarshal(raw, &img) != nil || img.MimeType == nil || img.Data == nil || *img.MimeType == "" || *img.Data == "" {
			return fmt.Sprintf("image %d needs a mime_type and data", i+1)
		}
	}
	return ""
}

// refusal says why a submit is outside this slice, or "".
func (r submitRequest) refusal() string {
	switch {
	case !r.Ordinary && (r.Chat || r.Zdit):
		return "`chat` and `zdit` apply only to an ordinary thread"
	case !r.Ordinary && r.Rerun:
		return "`rerun` applies only to an ordinary thread"
	case r.Ordinary && r.Profile != nil:
		return "`profile` does not apply to an ordinary thread"
	case r.Route != nil && (r.Chat || r.Zdit):
		return "`chat` and `zdit` apply only to an ordinary thread without a route"
	case r.Chat && r.Zdit:
		return "a submit is chat or zdit, not both"
	case r.Rerun && (r.Text != "" || len(r.Images) > 0):
		return "`rerun` runs the persisted history; send no text or images"
	case !r.Rerun && strings.TrimSpace(r.Text) == "" && len(r.Images) == 0:
		return "message is empty"
	case badImage(r.Images) != "":
		return badImage(r.Images)
	case len(r.Selection) > 0 && string(r.Selection) != "null" && string(r.Selection) != "[]":
		return "code selections are not served here"
	case r.Model != nil && r.Rerun:
		return "--model applies only when a thread is created; a rerun answers an existing one"
	case r.ThreadID == nil:
		return "a thread_id is required"
	case r.Follow != "" && r.Follow != "none" && r.Follow != "turn" && r.Follow != "settled":
		return "follow " + r.Follow + " is not served here (none, turn, or settled)"
	case r.Delivery != "" && r.Delivery != "queue" && r.Delivery != "steer":
		return "delivery " + r.Delivery + " is unknown"
	}
	return ""
}

func (s *Server) submit(ctx context.Context, conn net.Conn, r *bufio.Reader, line []byte) {
	var req submitRequest
	if err := json.Unmarshal(line, &req); err != nil {
		write(conn, errorReply("invalid", "decode submit: %v", err))
		return
	}
	if why := req.refusal(); why != "" {
		write(conn, errorReply("invalid", "%s", why))
		return
	}
	// As the engine service's OrdinaryClient: chat, zdit, or else a
	// service turn (routed or not: `zdx engine send --ordinary`).
	client := "service"
	switch {
	case req.Zdit:
		client = "zdit"
	case req.Chat:
		client = "chat"
	}
	t := Turn{Home: s.Home, Root: req.Root, ThreadID: *req.ThreadID, Text: req.Text, Images: req.Images, Client: client, Route: req.Route,
		Profile: !req.Ordinary, Runner: s.Runner, Env: s.Env, HelloTimeout: s.HelloTimeout, CancelGrace: s.CancelGrace}
	if refusal := s.openThread(t, req.Profile, req.Model); refusal != nil {
		write(conn, refusal)
		return
	}
	s.mu.Lock()
	th := s.threads[t.ThreadID]
	if th == nil {
		th = &threadState{}
		s.threads[t.ThreadID] = th
	}
	if len(th.queue) >= MaxQueued {
		s.mu.Unlock()
		write(conn, errorReply("busy", "thread %s has %d inputs waiting; retry later", t.ThreadID, MaxQueued))
		return
	}
	idle := th.idleHere()
	if refusal := s.acceptLease(th, t.ThreadID); refusal != nil {
		s.mu.Unlock()
		write(conn, refusal)
		return
	}
	s.mu.Unlock()
	var in Input
	var err error
	if req.Rerun {
		// A rerun answers the thread's kept failed message (retry.go); it
		// keeps no new input.
		if !idle {
			write(conn, errorReply("busy", "thread %s has work; retry once it is idle", t.ThreadID))
			return
		}
		s.mu.Lock()
		lease := th.lease
		s.mu.Unlock()
		t, in, err = s.retryTarget(t, lease)
		if err != nil {
			s.releaseIdleLease(th)
			write(conn, coordinatorError(err))
			return
		}
	} else {
		// Kept before the reply: an accepted input survives this process.
		t, in, err = Accept(t)
		if err != nil {
			s.releaseIdleLease(th)
			write(conn, errorReply("invalid", "%v", err))
			return
		}
	}
	s.mu.Lock()
	if req.Rerun && (th.running != nil || th.held != nil || len(th.queue) > 0 || th.reconciling || th.exclusive) {
		s.mu.Unlock()
		write(conn, errorReply("busy", "thread %s has work; retry once it is idle", t.ThreadID))
		return
	}
	s.nextID++
	q := &queued{id: s.nextID, turn: t, input: in, kind: "user"}
	if req.AuthoredText != nil {
		q.authored = *req.AuthoredText
	}
	reply := map[string]any{"reply": "submitted", "thread_id": t.ThreadID, "input_id": q.id, "in_turn": false}
	// The thread's route and root are the newest submit's, steered or not
	// (Rust records them before admission).
	if req.Route != nil {
		th.route = req.Route
	}
	th.root = t.Root
	// A steer joins the running turn at its next safe point; a closing or
	// absent turn means the normal queue. Admitted, the connection closes
	// after the reply: the running turn has its own follower.
	// A steer with images is queued, as the engine service queues one.
	if req.Delivery == "steer" && !req.Rerun && len(req.Images) == 0 && s.admitSteer(th, q) {
		s.mu.Unlock()
		log.Printf("zdx-go coordinator: thread %s: steer %d accepted for the running turn", t.ThreadID, q.id)
		reply["queued_ahead"], reply["in_turn"] = 0, true
		write(conn, reply)
		return
	}
	if req.Follow == "turn" || req.Follow == "settled" {
		q.follow = &subscriber{input: q.id, untilSettled: req.Follow == "settled", out: make(chan []byte, 256), done: make(chan struct{})}
		s.subs[q.follow] = struct{}{}
		// A Telegram-routed follower delivers the reply: its subscription
		// holds the turn, and only its direct reply carries the token.
		if req.Route != nil {
			token, err := newID()
			if err != nil {
				delete(s.subs, q.follow)
				s.releaseIdleLeaseLocked(th)
				s.mu.Unlock()
				_ = remove(s.Home, in.ID)
				write(conn, errorReply("internal", "make a holder token: %v", err))
				return
			}
			q.follow.token = token
			q.holder = &holderRef{sub: q.follow, replay: req.Replay}
			reply["holder"] = token
		}
	}
	th.ordinary = !t.Profile
	ahead := len(th.queue)
	if th.running != nil || th.held != nil {
		ahead++
	}
	reply["queued_ahead"] = ahead
	th.queue = append(th.queue, q)
	start := th.running == nil && th.held == nil
	s.mu.Unlock()
	if !write(conn, reply) && q.follow != nil {
		s.unsubscribe(q.follow)
	}
	if start {
		go s.drainThread(ctx, t.ThreadID)
	}
	if q.follow != nil {
		s.stream(ctx, conn, r, q.follow)
	}
}

// drainThread runs the thread's queue, one turn at a time, until it is
// empty.
func (s *Server) drainThread(ctx context.Context, threadID string) {
	s.mu.Lock()
	if th := s.threads[threadID]; th == nil || th.draining || th.reconciling || th.exclusive {
		s.mu.Unlock()
		return
	} else {
		th.draining = true
	}
	s.mu.Unlock()
	for {
		s.mu.Lock()
		th := s.threads[threadID]
		if len(th.queue) == 0 || th.running != nil || th.held != nil {
			th.draining = false
			s.releaseIdleLeaseLocked(th)
			s.mu.Unlock()
			s.emitSettled(threadID)
			return
		}
		if th.lease == nil {
			// Work queued without the lease: wait for it, as the engine
			// service's drain does (lease_for_drain).
			s.mu.Unlock()
			lease := s.waitForLease(ctx, s.Home, threadID)
			s.mu.Lock()
			if th.lease == nil {
				th.lease = lease
			} else if lease != nil {
				releaseLease(lease)
			}
			if len(th.queue) == 0 {
				s.mu.Unlock()
				continue
			}
		}
		q := th.queue[0]
		th.queue = th.queue[1:]
		var batch []*queued
		if q.kind == "worker_update" {
			// A worker result answers in the thread's route as it is now
			// (a routed submit may have moved it), as Rust routes it at
			// drain.
			q = s.withRoute(q, th.route)
			// Worker results waiting directly behind it run as one turn
			// (Rust's drain); a user input ends the batch. The batch is
			// kept before the thread shows it running, so a cancel always
			// finds what runs.
			for len(th.queue) > 0 && th.queue[0].kind == "worker_update" {
				batch = append(batch, th.queue[0])
				th.queue = th.queue[1:]
			}
			if len(batch) > 0 {
				var ok bool
				if q, ok = s.batchInputs(threadID, q, batch); !ok {
					th.queue = append(append([]*queued{}, batch...), th.queue...)
					batch = nil
				}
			}
		}
		s.nextID++
		turnID := s.nextID
		turnCtx, cancel := context.WithCancel(ctx)
		th.running = &running{turnID: turnID, inputID: q.id, cancel: cancel, steerOpen: true, peer: q.peer}
		if q.kind == "user" && q.authored != "" {
			th.running.userTexts = []string{q.authored}
		}
		for _, b := range batch {
			th.running.batch = append(th.running.batch, b.id)
			th.running.peer = th.running.peer || b.peer
		}
		run := th.running
		if q.follow != nil {
			q.follow.turn = turnID
		}
		s.mu.Unlock()
		inputs := []map[string]any{{"input_id": q.id}}
		for _, id := range run.batch {
			inputs = append(inputs, map[string]any{"input_id": id})
		}

		// The thread stays this coordinator's from the accepted input until
		// the queue is empty, delivery holds included (th.lease).
		s.mu.Lock()
		q.turn.Lease = th.lease
		s.mu.Unlock()
		var route any
		if q.turn.Route != nil {
			route = q.turn.Route
			// A routed turn nobody follows is held for the renderer
			// subscribed as it starts; one that connects later never
			// learned of the turn.
			if q.holder == nil && q.follow == nil {
				q.holder = s.currentRenderer()
			}
		}
		var touched []string
		if q.turn.Profile {
			s.mu.Lock()
			q.turn.Workers = s.ownerWorkers(threadID)
			s.mu.Unlock()
			q.turn.ThreadControls = ServedThreadControls
			configRoot := q.turn.Root
			q.turn.ToolCall = func(tool string, input json.RawMessage) json.RawMessage {
				return s.threadControl(threadID, configRoot, tool, input, func(id string) {
					// Called with s.mu held; first touch first.
					for _, seen := range touched {
						if seen == id {
							return
						}
					}
					touched = append(touched, id)
				})
			}
		}
		kind := q.kind
		if kind == "" {
			kind = "user"
		}
		s.emit(threadID, q.id, turnID, map[string]any{"type": "turn_started", "thread_id": threadID, "turn_id": turnID,
			"kind": kind, "inputs": inputs, "route": route, "followed": q.follow != nil})
		sawFinished := false
		var last finished
		q.turn.Emit = func(ev json.RawMessage) {
			var head finished
			_ = json.Unmarshal(ev, &head)
			if head.Type == "turn_finished" {
				sawFinished, last = true, head
				s.mu.Lock()
				run.steerOpen = false
				s.mu.Unlock()
			}
			if head.Type == "user_message_injected" {
				var injected struct {
					ID string `json:"id"`
				}
				_ = json.Unmarshal(ev, &injected)
				s.mu.Lock()
				for _, st := range run.steers {
					if strconv.FormatUint(st.q.id, 10) == injected.ID {
						// The user's words name orchestrators only once the
						// turn has read them.
						if !st.injected && st.q.kind == "user" && st.q.authored != "" {
							run.userTexts = append(run.userTexts, st.q.authored)
						}
						st.injected = true
					}
				}
				s.mu.Unlock()
			}
			s.emit(threadID, q.id, turnID, map[string]any{"type": "agent", "thread_id": threadID, "turn_id": turnID, "event": ev})
		}
		q.turn.Detach = s.detach
		q.turn.Files = func(path string) {
			s.mu.Lock()
			run.steerFile(path)
			s.mu.Unlock()
		}
		q.turn.Started = func(pid int) {
			log.Printf("zdx-go coordinator: turn %d of thread %s runs in a Rust runner (pid %d, %s)", turnID, threadID, pid, q.turn.Runner)
		}
		out := RunAccepted(turnCtx, q.turn, q.input)
		cancelled := turnCtx.Err() != nil
		cancel()
		if !sawFinished {
			// The runner reported no outcome: say how the turn ended.
			status := map[string]any{"status": "failed", "kind": "internal", "message": outcomeMessage(out)}
			if out.Result == NotStarted && cancelled {
				status = map[string]any{"status": "interrupted"}
			}
			ev, _ := json.Marshal(map[string]any{"type": "turn_finished", "status": status, "final_text": "", "messages": []any{}, "prior_message_count": 0})
			s.emit(threadID, q.id, turnID, map[string]any{"type": "agent", "thread_id": threadID, "turn_id": turnID, "event": json.RawMessage(ev)})
			last.Status.Status, last.Status.Message = status["status"].(string), outcomeMessage(out)
		}
		h := s.newHold(q, turnID, last)
		s.mu.Lock()
		run.steerOpen = false
		dropped := s.settleSteers(th, run, out, sawFinished)
		th.running = nil
		th.held = h
		s.mu.Unlock()
		if len(dropped) > 0 {
			s.emit(threadID, 0, 0, map[string]any{"type": "inputs_dropped", "thread_id": threadID, "input_ids": dropped})
		}
		s.mu.Lock()
		touchedWorkers := append([]string{}, touched...)
		peerSends := append([]peerSend{}, run.peerSends...)
		s.mu.Unlock()
		ended := map[string]any{"type": "turn_ended", "thread_id": threadID, "turn_id": turnID, "held": h != nil, "touched_workers": touchedWorkers}
		if len(peerSends) > 0 {
			ended["peer_messages"] = peerSends
		}
		s.emit(threadID, q.id, turnID, ended)
		if h != nil {
			s.waitForRelease(threadID, h)
		}
		if q.follow != nil {
			s.mu.Lock()
			until := q.follow.untilSettled
			if until {
				// From now on it follows the thread until it settles.
				q.follow.thread, q.follow.turnOver = threadID, true
			}
			s.mu.Unlock()
			if !until {
				q.follow.close()
			}
		}
	}
}

// emitSettled sends `settled` for threadID when it has nothing queued,
// running, held, or being set up here and none of its workers is busy, as
// the engine service sends it when a thread becomes settled, and ends the
// follow=settled followers whose turn ended.
func (s *Server) emitSettled(threadID string) {
	s.mu.Lock()
	th := s.threads[threadID]
	settled := (th == nil || (th.idleHere() && th.feedback == 0)) && !s.ownerBusy(threadID)
	var done []*subscriber
	if settled {
		for sub := range s.subs {
			if sub.untilSettled && sub.turnOver && sub.thread == threadID {
				done = append(done, sub)
			}
		}
	}
	s.mu.Unlock()
	if !settled {
		return
	}
	s.emit(threadID, 0, 0, map[string]any{"type": "settled", "thread_id": threadID})
	for _, sub := range done {
		sub.close()
	}
}

// withRoute is q with its turn and kept input routed to route, the kept
// input saved when that changed it (s.mu held).
func (s *Server) withRoute(q *queued, route *Route) *queued {
	if sameRoute(q.turn.Route, route) {
		return q
	}
	routed := *q
	routed.turn.Route, routed.input.Route = route, route
	routed.input.UpdatedAt = now()
	if err := save(s.Home, routed.input); err != nil {
		log.Printf("zdx-go coordinator: input %s: keep its new route: %v; it answers in its old one", q.input.ID, err)
		return q
	}
	return &routed
}

func sameRoute(a, b *Route) bool {
	switch {
	case a == nil || b == nil:
		return a == b
	case a.Chat != b.Chat:
		return false
	case a.Topic == nil || b.Topic == nil:
		return a.Topic == b.Topic
	}
	return *a.Topic == *b.Topic
}

// batchInputs makes head and the worker results behind it one input (s.mu
// held): their texts in arrival order, joined by blank lines (Rust's
// batch), kept as one input before the ones it replaces are removed. The
// batch runs only once every one of them is gone, so none is left to
// reconcile as never run; a stop between the two writes leaves the batch
// and the rest, never run again on their own. When the batch cannot be
// kept, or a replaced input cannot be removed, head runs alone and the
// rest wait again (false).
func (s *Server) batchInputs(threadID string, head *queued, rest []*queued) (*queued, bool) {
	texts := []string{head.turn.Text}
	for _, b := range rest {
		texts = append(texts, b.turn.Text)
	}
	t := head.turn
	t.Text = strings.Join(texts, "\n\n")
	peer := head.peer
	for _, b := range rest {
		peer = peer || b.peer
	}
	t, in, err := Accept(t)
	if err != nil {
		log.Printf("zdx-go coordinator: thread %s: keep the batch of %d worker results: %v; the first runs alone", threadID, len(rest)+1, err)
		return head, false
	}
	all := append([]*queued{head}, rest...)
	for i, b := range all {
		if err := remove(s.Home, b.input.ID); err != nil {
			log.Printf("zdx-go coordinator: thread %s: remove input %s for the batch: %v; the first runs alone", threadID, b.input.ID, err)
			// Undo: the inputs already removed are kept again, then the
			// batch goes.
			for _, back := range all[:i] {
				if err := save(s.Home, back.input); err != nil {
					log.Printf("zdx-go coordinator: thread %s: keep input %s again: %v", threadID, back.input.ID, err)
				}
			}
			if err := remove(s.Home, in.ID); err != nil {
				log.Printf("zdx-go coordinator: thread %s: remove the unused batch input %s: %v; reconcile or discard it", threadID, in.ID, err)
			}
			return head, false
		}
	}
	log.Printf("zdx-go coordinator: thread %s: batched %d pending worker updates into one turn", threadID, len(rest)+1)
	batched := *head
	batched.turn, batched.input, batched.peer = t, in, peer
	return &batched, true
}

func outcomeMessage(out Outcome) string {
	msg := "the turn did not complete (" + out.Result + "): " + out.Reason
	if out.Input != "" {
		msg += "; the message is kept as coordinator input " + out.Input
	}
	return msg
}

// emit sends ev to the thread's subscribers and to the follower of its
// input. A subscriber that cannot keep up is dropped (its connection
// closes), so one slow client never holds a turn.
func (s *Server) emit(threadID string, inputID, turnID uint64, ev map[string]any) {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.emitLocked(threadID, inputID, turnID, ev)
}

// emitLocked is emit with s.mu held.
func (s *Server) emitLocked(threadID string, inputID, turnID uint64, ev map[string]any) {
	data, err := json.Marshal(map[string]any{"reply": "event", "event": ev})
	if err != nil {
		return
	}
	for sub := range s.subs {
		if !sub.renderer && (threadID == "" || sub.thread != threadID) && !(sub.input == inputID && sub.input != 0 && (sub.turn == turnID || sub.turn == 0)) {
			continue
		}
		select {
		case sub.out <- data:
		default:
			delete(s.subs, sub)
			sub.close()
			s.notifyLocked()
		}
	}
}

func (s *Server) unsubscribe(sub *subscriber) {
	s.mu.Lock()
	delete(s.subs, sub)
	s.notifyLocked()
	s.mu.Unlock()
	sub.close()
}

// stream writes sub's events until it closes or the client goes away.
func (s *Server) stream(ctx context.Context, conn net.Conn, r *bufio.Reader, sub *subscriber) {
	gone := make(chan struct{})
	go func() {
		_, _ = r.ReadByte() // any read end means the client closed
		close(gone)
	}()
	defer s.unsubscribe(sub)
	for {
		select {
		case data := <-sub.out:
			_ = conn.SetWriteDeadline(time.Now().Add(10 * time.Second))
			if _, err := conn.Write(append(data, '\n')); err != nil {
				return
			}
		case <-sub.done:
			// Flush what was queued before the close.
			for {
				select {
				case data := <-sub.out:
					if _, err := conn.Write(append(data, '\n')); err != nil {
						return
					}
				default:
					return
				}
			}
		case <-gone:
			return
		case <-ctx.Done():
			return
		}
	}
}

func (s *Server) subscribe(ctx context.Context, conn net.Conn, r *bufio.Reader, line []byte) {
	var req struct {
		Renderer bool    `json:"renderer"`
		Replay   bool    `json:"replay"`
		ThreadID *string `json:"thread_id"`
	}
	_ = json.Unmarshal(line, &req)
	if req.Renderer {
		s.subscribeRenderer(ctx, conn, r, req.Replay, req.ThreadID != nil)
		return
	}
	if req.ThreadID == nil || !validName(*req.ThreadID) {
		write(conn, errorReply("invalid", "a subscription names one thread (thread_id), or is the renderer's"))
		return
	}
	sub := &subscriber{thread: *req.ThreadID, out: make(chan []byte, 1024), done: make(chan struct{})}
	s.mu.Lock()
	s.subs[sub] = struct{}{}
	s.mu.Unlock()
	if !write(conn, map[string]any{"reply": "ok"}) {
		s.unsubscribe(sub)
		return
	}
	s.stream(ctx, conn, r, sub)
}

func (s *Server) cancelOp(conn net.Conn, line []byte) {
	var req struct {
		ThreadID   string  `json:"thread_id"`
		InputID    *uint64 `json:"input_id"`
		TurnID     *uint64 `json:"turn_id"`
		ClearQueue bool    `json:"clear_queue"`
	}
	if err := json.Unmarshal(line, &req); err != nil || req.ThreadID == "" {
		write(conn, errorReply("invalid", "cancel needs a thread_id"))
		return
	}
	s.mu.Lock()
	th := s.threads[req.ThreadID]
	cancelledTurn := false
	var dropped []uint64
	var droppedFollowers []*subscriber
	if th != nil {
		if r := th.running; r != nil {
			holds := req.InputID == nil || *req.InputID == r.inputID || slices.Contains(r.batch, *req.InputID)
			for _, st := range r.steers {
				holds = holds || *req.InputID == st.q.id
			}
			if holds && (req.TurnID == nil || *req.TurnID == r.turnID) {
				// No more steers join a cancelled turn; when it ends, its
				// unread user steers are dropped and its unread worker
				// results queued again, unless the cancel clears the queue.
				r.cancelled, r.steerOpen = true, false
				r.dropSteers = r.dropSteers || req.ClearQueue
				// Steers whose lines never reached a steer file (the
				// runner has none yet) were never read: a cancel that
				// clears the queue drops them now, as Rust drains its
				// inbox. The others wait for the turn's end.
				if req.ClearQueue && r.steerPath == "" {
					kept := r.steers[:0]
					for _, st := range r.steers {
						if err := remove(st.q.turn.Home, st.q.input.ID); err != nil {
							// Still the turn's: settled at its end.
							log.Printf("zdx-go coordinator: thread %s: drop steer %d: %v", req.ThreadID, st.q.id, err)
							kept = append(kept, st)
							continue
						}
						dropped = append(dropped, st.q.id)
					}
					r.steers = kept
					if len(kept) == 0 {
						r.pendingSteers = nil
					}
				}
				r.cancel()
				cancelledTurn = true
			}
		}
		keepQ := th.queue[:0]
		for _, q := range th.queue {
			drop := req.ClearQueue || (req.InputID != nil && *req.InputID == q.id)
			if req.InputID == nil && req.TurnID == nil && !req.ClearQueue {
				drop = false
			}
			if drop {
				dropped = append(dropped, q.id)
				// Dropped by its client before anything ran: not kept.
				_ = remove(q.turn.Home, q.input.ID)
				if q.follow != nil {
					droppedFollowers = append(droppedFollowers, q.follow)
				}
				continue
			}
			keepQ = append(keepQ, q)
		}
		th.queue = keepQ
	}
	s.mu.Unlock()
	if len(dropped) > 0 {
		s.emit(req.ThreadID, 0, 0, map[string]any{"type": "inputs_dropped", "thread_id": req.ThreadID, "input_ids": dropped})
	}
	for _, f := range droppedFollowers {
		f.close()
	}
	if dropped == nil {
		dropped = []uint64{}
	}
	write(conn, map[string]any{"reply": "cancelled", "thread_id": req.ThreadID, "cancelled_turn": cancelledTurn, "dropped_inputs": dropped})
}

// idleHere: this server has no work for the thread.
func (th *threadState) idleHere() bool {
	return th.running == nil && th.held == nil && len(th.queue) == 0 && !th.draining && !th.reconciling && !th.exclusive
}

// acceptLease takes the thread's run lease for the first input accepted
// while it is idle here, as the engine service does (acquire_for_submit):
// another run holding it is a `conflict` and nothing is kept. A thread
// with work here keeps the lease it has, or its drain waits for one.
// s.mu held.
func (s *Server) acceptLease(th *threadState, threadID string) map[string]any {
	if th.lease != nil || !th.idleHere() {
		return nil
	}
	lease, err := lockLease(s.Home, threadID)
	if errors.Is(err, errBusy) {
		return errorReply("conflict", "thread '%s' has a turn running elsewhere; only one run may write a thread at a time", threadID)
	}
	if err != nil {
		return errorReply("internal", "take the run lease: %v", err)
	}
	th.lease = lease
	return nil
}

// releaseIdleLease releases the thread's lease when it has no work here (an
// accepted input that was not queued after all).
func (s *Server) releaseIdleLease(th *threadState) {
	s.mu.Lock()
	s.releaseIdleLeaseLocked(th)
	s.mu.Unlock()
}

// releaseIdleLeaseLocked waits for the record_delivery writes that use the
// lease (leaseWrites): each one releases it when it ends.
func (s *Server) releaseIdleLeaseLocked(th *threadState) {
	if th.lease != nil && th.idleHere() && th.leaseWrites == 0 {
		releaseLease(th.lease)
		th.lease = nil
	}
}

// openThread has the runner open a submit's thread before its input is
// accepted, where the engine service opens it: a persistent-profile thread
// (created as an orchestrator thread when it does not exist), and with a
// model (`--model`) a new thread created with it. The runner's refusals are
// relayed as it answers them. A model for an ordinary thread this server
// already has work for (its file may not be written yet) is refused as the
// service refuses a model for an existing ordinary thread (`invalid`); a
// profile thread is written at its first submit, so the runner refuses it.
// The error reply to send, or nil.
func (s *Server) openThread(t Turn, profile, model *string) map[string]any {
	if model != nil && !t.Profile {
		s.mu.Lock()
		th := s.threads[t.ThreadID]
		busy := th != nil && !th.idleHere()
		s.mu.Unlock()
		if busy {
			return errorReply("invalid", "--model applies only when a thread is created; thread '%s' exists", t.ThreadID)
		}
	}
	if t.Profile {
		return s.openProfileThread(t, profile, model)
	}
	if model == nil {
		return nil
	}
	line, _ := json.Marshal(map[string]any{"op": "coordinator_open_ordinary_thread", "thread_id": t.ThreadID, "root": t.Root, "model": *model})
	_, refusal := s.threadOpened(line)
	return refusal
}

// resetThread deletes a thread's history (`/new` in a chat without
// topics), as the engine service's reset_thread does: refused with
// `conflict` while this server has work for the thread (queued, running,
// held, or its inputs being reconciled); else the runner deletes the
// thread file under the thread's run lease, so a run elsewhere (a chat
// TUI, `zdx exec`) is a `conflict` too. A submit meanwhile waits in the
// queue and runs on the new, empty thread. Once the file is gone, the
// thread's kept inputs that no live coordinator works on are dropped:
// they were messages of the deleted history, and a retry must not send
// them into the new one.
func (s *Server) resetThread(ctx context.Context, conn net.Conn, line []byte) {
	var req struct {
		ThreadID *string `json:"thread_id"`
	}
	if err := json.Unmarshal(line, &req); err != nil || req.ThreadID == nil {
		if err == nil {
			err = errors.New("missing field `thread_id`")
		}
		write(conn, errorReply("invalid", "decode reset_thread: %v", err))
		return
	}
	id := *req.ThreadID
	s.mu.Lock()
	th := s.threads[id]
	if th != nil && (th.running != nil || th.held != nil || len(th.queue) > 0 || th.draining || th.reconciling || th.exclusive) {
		s.mu.Unlock()
		write(conn, errorReply("conflict", "thread '%s' has work queued or running; cancel it first", id))
		return
	}
	created := th == nil
	if created {
		th = &threadState{}
		s.threads[id] = th
	}
	th.exclusive = true
	s.mu.Unlock()
	// Taken before the delete: an input a submit keeps meanwhile is the
	// new thread's.
	stale := s.staleInputs(id)
	reply, err := s.runThreadOp(ctx, line, nil, false)
	var head struct {
		Reply string `json:"reply"`
	}
	reset := err == nil && json.Unmarshal(reply, &head) == nil && head.Reply == "ok"
	if reset {
		s.mu.Lock()
		delete(s.profiles, id)
		s.mu.Unlock()
		for _, in := range stale {
			if err := remove(s.Home, in.ID); err != nil {
				log.Printf("zdx-go coordinator: thread %s was reset, but its kept input %s (%s) cannot be dropped: %v", id, in.ID, in.State, err)
				continue
			}
			log.Printf("zdx-go coordinator: thread %s was reset; its kept input %s (%s) is dropped", id, in.ID, in.State)
		}
	}
	s.mu.Lock()
	th.exclusive = false
	empty := th.running == nil && th.held == nil && len(th.queue) == 0 && !th.draining && !th.reconciling
	if empty && th.feedback == 0 && (reset || created) && s.threads[id] == th {
		delete(s.threads, id)
	}
	start := len(th.queue) > 0 && th.running == nil && th.held == nil
	s.mu.Unlock()
	if start {
		go s.drainThread(ctx, id)
	}
	if err != nil {
		write(conn, errorReply("internal", "%v", err))
		return
	}
	_ = conn.SetWriteDeadline(time.Now().Add(10 * time.Second))
	_, _ = conn.Write(append(reply, '\n'))
}

// updateThread has the runner apply a metadata change. One that makes the
// thread a persistent profile is refused with `conflict`, as the engine
// service refuses it, while the thread has work here or its last submit
// here was an ordinary one; else the queue waits while the runner writes
// it (its worker exec contract: a runner that cannot run profile turns
// refuses), so no turn of the old kind starts meanwhile.
func (s *Server) updateThread(ctx context.Context, conn net.Conn, line []byte) {
	var req struct {
		ThreadID          string          `json:"thread_id"`
		PersistentProfile json.RawMessage `json:"persistent_profile"`
	}
	_ = json.Unmarshal(line, &req)
	if len(req.PersistentProfile) == 0 || string(req.PersistentProfile) == "null" {
		s.threadOp(ctx, conn, line)
		return
	}
	s.mu.Lock()
	th := s.threads[req.ThreadID]
	if th != nil && (th.running != nil || th.held != nil || len(th.queue) > 0 || th.draining || th.reconciling || th.exclusive || th.ordinary) {
		s.mu.Unlock()
		write(conn, errorReply("conflict", "thread '%s' runs here as an ordinary thread; it cannot take a profile", req.ThreadID))
		return
	}
	created := th == nil
	if created {
		th = &threadState{}
		s.threads[req.ThreadID] = th
	}
	th.exclusive = true
	s.mu.Unlock()
	reply, err := s.runWorkerOp(ctx, line)
	s.mu.Lock()
	th.exclusive = false
	if created && th.running == nil && th.held == nil && len(th.queue) == 0 && !th.draining && th.feedback == 0 && s.threads[req.ThreadID] == th {
		delete(s.threads, req.ThreadID)
	}
	start := len(th.queue) > 0 && th.running == nil && th.held == nil
	s.mu.Unlock()
	if start {
		go s.drainThread(ctx, req.ThreadID)
	}
	if err != nil {
		write(conn, errorReply("internal", "%v", err))
		return
	}
	var answer struct {
		Reply string `json:"reply"`
	}
	var name string
	if json.Unmarshal(reply, &answer) == nil && answer.Reply == "thread_updated" && json.Unmarshal(req.PersistentProfile, &name) == nil {
		s.setProfile(req.ThreadID, name)
	}
	_ = conn.SetWriteDeadline(time.Now().Add(10 * time.Second))
	_, _ = conn.Write(append(reply, '\n'))
}

// staleInputs are the thread's kept inputs that no live coordinator works
// on: every one but a pending input whose owner runs (this server's
// accepted submits included).
func (s *Server) staleInputs(threadID string) []Input {
	all, err := Inputs(s.Home)
	if err != nil {
		log.Printf("zdx-go coordinator: some kept inputs cannot be read; a reset of thread %s keeps them: %v", threadID, err)
	}
	var out []Input
	for _, in := range all {
		if in.ThreadID != threadID || (in.State == StatePending && in.Owner != 0 && (in.Owner == os.Getpid() || alive(in.Owner))) {
			continue
		}
		out = append(out, in)
	}
	return out
}

// threadOp has the runner answer a catalog or update_thread request line
// (`zdx engine thread-op`): the engine service's own functions, so the
// answer, and any metadata write (under the thread file's lock), are
// Rust's. The reply line is relayed as the runner printed it.
func (s *Server) threadOp(ctx context.Context, conn net.Conn, line []byte) {
	var head struct {
		Op string `json:"op"`
	}
	_ = json.Unmarshal(line, &head)
	if liveWorkerViews[head.Op] {
		var req map[string]json.RawMessage
		if err := json.Unmarshal(line, &req); err != nil {
			write(conn, errorReply("invalid", "decode %s: %v", head.Op, err))
			return
		}
		s.mu.Lock()
		workers, _ := json.Marshal(s.listWorkers(nil))
		s.mu.Unlock()
		req["workers"] = workers
		line, _ = json.Marshal(req)
	}
	reply, err := s.runThreadOp(ctx, line, nil, false)
	if err != nil {
		write(conn, errorReply("internal", "%v", err))
		return
	}
	_ = conn.SetWriteDeadline(time.Now().Add(10 * time.Second))
	_, _ = conn.Write(append(reply, '\n'))
}

// runThreadOp has the runner answer one request line and returns its reply
// line. lease, when set, is the thread's run lease (descriptor 3, for a
// record_delivery); interrupted writes a record with its pending items
// unknown.
func (s *Server) runThreadOp(ctx context.Context, line []byte, lease *os.File, interrupted bool) ([]byte, error) {
	return s.runThreadOpWith(ctx, line, lease, interrupted, nil)
}

// runWorkerOp is runThreadOp for a request that decides on this
// coordinator's workers: the runner gets `--worker-exec`, and one that
// cannot run them refuses before it reads the request (a build from
// before the flag rejects it).
func (s *Server) runWorkerOp(ctx context.Context, line []byte) ([]byte, error) {
	reply, err := s.runThreadOpWith(ctx, line, nil, false, []string{"--worker-exec", strconv.Itoa(WorkerExec)})
	if err != nil {
		return nil, fmt.Errorf("the runner %s did not answer a worker request of worker exec %d: %w", s.Runner, WorkerExec, err)
	}
	return reply, nil
}

// longOp marks a context whose own deadline bounds a thread-op instead of
// ThreadOpTimeout (a transcription).
type longOp struct{}

func (s *Server) runThreadOpWith(ctx context.Context, line []byte, lease *os.File, interrupted bool, extra []string) ([]byte, error) {
	if ctx.Value(longOp{}) == nil {
		var cancel context.CancelFunc
		ctx, cancel = context.WithTimeout(ctx, ThreadOpTimeout)
		defer cancel()
	}
	if err := runnable(s.Runner); err != nil {
		return nil, err
	}
	args := append([]string{"--root", s.Root, "engine", "thread-op", "--protocol", strconv.Itoa(Protocol)}, extra...)
	if lease != nil {
		args = append(args, "--run-lease-fd", "3")
	}
	if interrupted {
		args = append(args, "--interrupted")
	}
	cmd := exec.CommandContext(ctx, s.Runner, args...)
	cmd.Dir = s.Root
	cmd.Env = runnerEnv(Turn{Home: s.Home, Env: s.Env})
	cmd.Stdin = bytes.NewReader(append(append([]byte(nil), line...), '\n'))
	if lease != nil {
		cmd.ExtraFiles = []*os.File{lease}
	}
	var stdout bytes.Buffer
	stderr := &tail{}
	cmd.Stdout, cmd.Stderr = &stdout, stderr
	if err := cmd.Run(); err != nil {
		return nil, fmt.Errorf("the runner cannot answer this: %v: %s", err, stderr.lines(8))
	}
	reply := bytes.TrimSpace(stdout.Bytes())
	var head struct {
		Reply string `json:"reply"`
	}
	if json.Unmarshal(reply, &head) != nil || head.Reply == "" || bytes.ContainsRune(reply, '\n') {
		return nil, errors.New("the runner's answer cannot be read")
	}
	return reply, nil
}
