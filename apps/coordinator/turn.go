// Package coordinator is a first slice of a Go engine coordinator: it runs
// one ordinary turn through a pinned Rust runner (`zdx engine chat-turn`,
// child protocol 2, docs/SPEC.md §18 Chat turn runner) and owns only what a
// coordinator owns: the thread's run lease, the turn's input and steer
// files, the runner process, the compatibility check, and the outcome.
//
// The runner is the only writer of the thread file; the coordinator never
// writes a thread event. Every input is written to its own durable store
// before anything runs (Input) and removed only once its turn is saved.
// When a runner stops after the go without a saved outcome, the same
// runner reconciles the thread under the same lease (`zdx engine
// reconcile-turn`, Reconcile): a message it never saved leaves the input
// not_started (sent again as a new message); a saved message whose turn has
// no answer gets its failure saved and leaves the input recorded (answered
// again only by an explicit rerun, which sends no new message); anything
// else stays ambiguous, a saved answer the runner did not report included:
// the thread has no line that shows a turn finished.
//
// Not in this slice: persistent-profile turns and their thread controls,
// steering, images, and any fallback that runs the turn somewhere else.
// Telegram-routed turns and their delivery holds are served by Server.
package coordinator

import (
	"bufio"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"os"
	"os/exec"
	"path/filepath"
	"regexp"
	"strconv"
	"strings"
	"sync"
	"time"
)

// Protocol is the child protocol this coordinator speaks.
const Protocol = 2

// WorkerExec is the worker exec contract this coordinator runs its
// workers with (Rust coordinator_ops::WORKER_EXEC): their prompts as `zdx
// exec --worker-exec N` of the runner, read for `worker_activity` lines,
// and the runner's decisions on them (`thread-op --worker-exec N`, a
// profile turn's child input `worker_exec`). Every process started for
// workers checks it before it does anything, so a runner that cannot run
// them refuses there, whatever binary the path holds by then. 3: a worker
// can run as the subagent its thread records, which an older runner would
// ignore.
const WorkerExec = 3

// goLine starts the turn: the first line the runner reads on its stdin.
var goLine = []byte("\"go\"\n")

// stdinHeldLine follows the go, in the same write (child_turn.rs
// STDIN_HELD_LINE): this coordinator keeps the runner's stdin open until
// the runner exits, so its end, even after the turn is saved, tells the
// runner the coordinator is gone. The runner then stops waiting for its
// background commands. One
// write (below PIPE_BUF, so whole or nothing) leaves no window in which a
// runner has the go but not the line. A runner that does not know the
// line skips it.
var stdinHeldLine = []byte("\"stdin_held\"\n")

// Defaults of the runner protocol (child_turn.rs).
const (
	DefaultHelloTimeout = 30 * time.Second
	DefaultCancelGrace  = 15 * time.Second
)

// Outcome results.
const (
	// Saved: the runner saved the turn (Status says how it ended).
	Saved = "saved"
	// NotStarted: no runner got the go; the input is kept, retryable.
	NotStarted = StateNotStarted
	// Recorded: the message is saved and its turn ended without an answer;
	// the input is kept for an explicit rerun.
	Recorded = StateRecorded
	// Ambiguous: what happened is unknown; the input is kept and is never
	// sent again on its own.
	Ambiguous = StateAmbiguous
)

// Route is the Telegram chat and topic a routed turn answers in.
type Route struct {
	Chat  int64  `json:"chat"`
	Topic *int64 `json:"topic"`
}

// Turn is one ordinary turn to run.
type Turn struct {
	// Home is the ZDX home the runner and the coordinator share.
	Home string
	// Root is the absolute config root (and run root of a new thread).
	Root     string
	ThreadID string
	Text     string
	// Images are the message's inline images (Rust InputImage objects,
	// `{mime_type, data}`), as the client sent them; none for a rerun.
	Images []json.RawMessage
	// Client picks the runner's instruction layer: service (the
	// non-interactive layer), chat, or zdit.
	Client string
	// Route makes it a Telegram turn (client service): the runner uses the
	// Telegram layer and reply length.
	Route *Route
	// Profile makes it a persistent-profile (orchestrator) turn of an
	// existing profile thread (client service): Workers are its workers as
	// the coordinator holds them when the turn starts (Rust WorkerSnapshot
	// objects), and the model is offered only ThreadControls.
	Profile        bool
	Workers        []json.RawMessage
	ThreadControls []string
	// ToolCall runs one thread-control call of the turn and returns its
	// ToolOutput object; nil refuses every call. It is never called after
	// the turn is cancelled or its runner reported the outcome.
	ToolCall func(tool string, input json.RawMessage) json.RawMessage
	// Lease, when set, is the thread's run lease the caller already holds
	// (lockLease) and keeps after the attempt (a delivery hold); unset, the
	// attempt takes its own and releases it.
	Lease *os.File
	// Runner is the absolute path of the pinned Rust runner (a zdx
	// binary). Never looked up on PATH, never this program.
	Runner string
	// Rerun answers the thread's saved last message (Retry of a recorded
	// input); Text is then empty.
	Rerun bool
	// Env is the runner's environment; nil is this process's. ZDX_HOME is
	// always set to Home.
	Env          []string
	HelloTimeout time.Duration
	CancelGrace  time.Duration
	// Emit gets each agent event of the turn, in order, as the runner wrote
	// it (one `event` object).
	Emit func(json.RawMessage)
	// Started, when set, gets the runner's process id once it started.
	Started func(pid int)
	// Files, when set, gets the turn's steer file before the runner
	// starts: lines appended to it are the turn's steers (SteerLine).
	Files func(steer string)
	// Detach, when set, lets a saved turn's runner wait for its background
	// commands after the attempt returns (the lease is free by then):
	// Detach gets stop (ends its process group) and done (closed once it
	// exited and its turn files are removed). Unset, the attempt waits.
	Detach func(stop func(), done <-chan struct{})
}

// Outcome is how a turn ended for the coordinator.
type Outcome struct {
	Result string `json:"result"`
	// Status of a saved turn: completed, failed, or interrupted.
	Status    string `json:"status,omitempty"`
	FinalText string `json:"final_text,omitempty"`
	Reason    string `json:"reason,omitempty"`
	// Input is the id of the kept input (not_started, recorded, ambiguous).
	Input string `json:"input,omitempty"`
}

var threadIDPattern = regexp.MustCompile(`^[A-Za-z0-9._-]+$`)

func validName(s string) bool {
	return threadIDPattern.MatchString(s) && s != "." && s != ".."
}

func (t *Turn) validate() error {
	switch {
	case !validName(t.ThreadID):
		return fmt.Errorf("invalid thread id %q: use letters, digits, '-', '_', '.'", t.ThreadID)
	case !filepath.IsAbs(t.Root):
		return fmt.Errorf("root %q must be absolute", t.Root)
	case !filepath.IsAbs(t.Runner):
		return fmt.Errorf("runner %q must be an absolute path", t.Runner)
	case t.Rerun && (t.Text != "" || len(t.Images) > 0):
		return errors.New("a rerun sends no message")
	case t.Route != nil && t.Client != "service":
		return errors.New("a routed turn is a service turn, not a chat or zdit one")
	case t.Profile && (t.Client != "service" || t.Rerun):
		return errors.New("a persistent-profile turn is a service turn and is never rerun")
	case !filepath.IsAbs(t.Home):
		return fmt.Errorf("ZDX home %q must be absolute", t.Home)
	case !t.Rerun && t.Text == "" && len(t.Images) == 0:
		return errors.New("empty message")
	}
	switch t.Client {
	case "service", "chat", "zdit":
	default:
		return fmt.Errorf("client %q: use service, chat, or zdit", t.Client)
	}
	if info, err := os.Stat(t.Root); err != nil || !info.IsDir() {
		return fmt.Errorf("root %q is not a directory", t.Root)
	}
	if t.HelloTimeout <= 0 {
		t.HelloTimeout = DefaultHelloTimeout
	}
	if t.CancelGrace <= 0 {
		t.CancelGrace = DefaultCancelGrace
	}
	return nil
}

// Run takes the input and runs its turn. An error means the request was
// invalid and nothing was taken; every other end is an Outcome, and every
// end but Saved keeps the input. Cancelling ctx before the runner got the
// go runs nothing; after it, the runner is interrupted and saves the turn.
func Run(ctx context.Context, t Turn) (Outcome, error) {
	t, in, err := Accept(t)
	if err != nil {
		return Outcome{}, err
	}
	return RunAccepted(ctx, t, in), nil
}

// Accept validates t and keeps its input, pending with no runner started
// (Reconcile marks such an input not_started). The returned Turn has its
// defaults filled in.
func Accept(t Turn) (Turn, Input, error) {
	t.Rerun = false
	if err := t.validate(); err != nil {
		return t, Input{}, err
	}
	id, err := newID()
	if err != nil {
		return t, Input{}, err
	}
	stamp := now()
	in := Input{ID: id, ThreadID: t.ThreadID, Root: t.Root, Client: t.Client, Route: t.Route, Profile: t.Profile, Text: t.Text, Images: t.Images,
		State: StatePending, Runner: t.Runner, Owner: os.Getpid(), CreatedAt: stamp, UpdatedAt: stamp}
	if err := save(t.Home, in); err != nil {
		return t, Input{}, fmt.Errorf("keep the input: %w", err)
	}
	return t, in, nil
}

// RunAccepted runs the turn of an input Accept kept.
func RunAccepted(ctx context.Context, t Turn, in Input) Outcome {
	return run(ctx, t, in)
}

// Retry sends a kept input again, with runner (or the one it was taken
// with). A not_started input runs as a new message. A recorded input runs
// only with rerun: it answers the saved message (no new message), after
// the runner confirms under the lease that the message is still the
// thread's last one and has no answer; part of its first turn may have
// run, so tools can run twice. A pending or ambiguous input is refused:
// Reconcile it first.
func Retry(ctx context.Context, t Turn, id string, rerun bool) (Outcome, error) {
	in, err := LoadInput(t.Home, id)
	if err != nil {
		return Outcome{}, err
	}
	switch in.State {
	case StateNotStarted:
		t.Rerun = false
	case StateRecorded:
		if !rerun {
			return Outcome{}, fmt.Errorf("input %s is recorded: its message is saved and part of its turn may have run (%s); pass --rerun to answer the saved message again", id, in.Reason)
		}
		t.Rerun = true
	default:
		return Outcome{}, fmt.Errorf("input %s is %s: reconcile it first (%s)", id, in.State, in.Reason)
	}
	t.ThreadID, t.Root, t.Client, t.Route, t.Profile = in.ThreadID, in.Root, in.Client, in.Route, in.Profile
	t.Text, t.Images = in.Text, in.Images
	if t.Rerun {
		t.Text, t.Images = "", nil
	}
	if t.Runner == "" {
		t.Runner = in.Runner
	}
	if err := t.validate(); err != nil {
		return Outcome{}, err
	}
	in.Runner = t.Runner
	return run(ctx, t, in), nil
}

// keep records how the input ended. A failed write leaves it pending,
// which reads as ambiguous: never retried on its own.
func keep(t Turn, in Input, state, reason string) Outcome {
	in.State, in.Reason, in.UpdatedAt = state, reason, now()
	if err := save(t.Home, in); err != nil {
		reason += fmt.Sprintf(" (the input stays %s: %v)", StatePending, err)
	}
	return Outcome{Result: state, Reason: reason, Input: in.ID}
}

// childInput is the runner's input file (protocol 2; the runner refuses a
// field it does not know, or a missing one).
type childInput struct {
	Text       string            `json:"text"`
	Route      *Route            `json:"route"`
	Images     []json.RawMessage `json:"images"`
	Rerun      bool              `json:"rerun"`
	ConfigRoot string            `json:"config_root"`
	Client     string            `json:"client"`
	// Profile is the workers of a persistent-profile turn (null for an
	// ordinary one).
	Profile        *[]json.RawMessage `json:"profile"`
	ThreadControls []string           `json:"thread_controls,omitempty"`
	// WorkerExec is set for a persistent-profile turn: a runner that
	// cannot run this coordinator's workers refuses the turn before it
	// runs anything (a build from before the field: an unknown field).
	WorkerExec int `json:"worker_exec,omitempty"`
}

// profileInput is t's childInput profile and thread controls.
func (t Turn) profileInput() (*[]json.RawMessage, []string) {
	if !t.Profile {
		return nil, nil
	}
	workers := append([]json.RawMessage{}, t.Workers...)
	controls := t.ThreadControls
	if controls == nil {
		controls = []string{}
	}
	return &workers, controls
}

// childLine is one line of the runner's stdout; exactly one field is set.
type childLine struct {
	Hello *struct {
		Protocol int `json:"protocol"`
	} `json:"hello"`
	Refused *struct {
		Reason string `json:"reason"`
	} `json:"refused"`
	Event    json.RawMessage `json:"event"`
	ToolCall *struct {
		ID    uint64          `json:"id"`
		Tool  string          `json:"tool"`
		Input json.RawMessage `json:"input"`
	} `json:"tool_call"`
}

// parseLine reads one stdout line: persisted, a known line, or neither
// (skipped).
func parseLine(raw []byte) (line childLine, persisted, known bool) {
	trimmed := strings.TrimSpace(string(raw))
	if trimmed == `"persisted"` {
		return childLine{}, true, true
	}
	if err := json.Unmarshal([]byte(trimmed), &line); err != nil {
		return childLine{}, false, false
	}
	known = line.Hello != nil || line.Refused != nil || line.Event != nil || line.ToolCall != nil
	return line, false, known
}

type finished struct {
	Type   string `json:"type"`
	Status struct {
		Status  string `json:"status"`
		Message string `json:"message"`
	} `json:"status"`
	FinalText string `json:"final_text"`
}

// tail keeps the last bytes a writer got.
type tail struct {
	mu  sync.Mutex
	buf []byte
}

func (w *tail) Write(p []byte) (int, error) {
	w.mu.Lock()
	defer w.mu.Unlock()
	w.buf = append(w.buf, p...)
	if len(w.buf) > 8<<10 {
		w.buf = w.buf[len(w.buf)-8<<10:]
	}
	return len(p), nil
}

func (w *tail) lines(n int) string {
	w.mu.Lock()
	defer w.mu.Unlock()
	all := strings.Split(strings.TrimSpace(string(w.buf)), "\n")
	if len(all) > n {
		all = all[len(all)-n:]
	}
	return strings.Join(all, " | ")
}

// gate is how the compatibility check ended.
type gate int

const (
	gateAccepted gate = iota
	// gateRefused: the runner never got the go, so it ran nothing.
	gateRefused
	// gateCancelled: cancelled before the go; nothing ran.
	gateCancelled
	// gateUnchecked: the runner may have started without a whole go.
	gateUnchecked
)

func runnable(path string) error {
	if info, err := os.Stat(path); err != nil || !info.Mode().IsRegular() || info.Mode()&0o111 == 0 {
		return fmt.Errorf("runner %s is missing or not executable", path)
	}
	return nil
}

func runnerEnv(t Turn) []string {
	env := t.Env
	if env == nil {
		env = os.Environ()
	}
	return append(append([]string(nil), env...), "ZDX_HOME="+t.Home)
}

// run is one attempt of in's turn. Until the runner gets the go, an end
// leaves in as it was (not_started, or recorded for a rerun).
func run(ctx context.Context, t Turn, in Input) Outcome {
	untouched := StateNotStarted
	if t.Rerun {
		untouched = StateRecorded
	}
	lease := t.Lease
	var own *os.File
	if lease == nil {
		var err error
		own, err = lockLease(t.Home, t.ThreadID)
		if errors.Is(err, errBusy) {
			return keep(t, in, untouched, "thread "+t.ThreadID+" is busy: "+err.Error())
		}
		if err != nil {
			return keep(t, in, untouched, "take the run lease: "+err.Error())
		}
		defer func() {
			if own != nil {
				releaseLease(own)
			}
		}()
		lease = own
	}
	if err := runnable(t.Runner); err != nil {
		return keep(t, in, untouched, err.Error())
	}
	if t.Rerun {
		// The rerun answers the thread's last message: it must be this
		// input's, saved, and without an answer. The check may save its
		// failure first, so the rerun's history ends as a failed turn.
		rec, err := reconcileLocked(ctx, t, in, lease)
		switch {
		case err != nil:
			return keep(t, in, StateRecorded, "the rerun did not start: could not check the thread: "+err.Error())
		case !rec.LastUser || (rec.State != recFailed && rec.State != recInterrupted):
			out := settle(t, in, rec, nil, true)
			out.Reason = "the rerun did not start: " + out.Reason
			return out
		}
	} else {
		since, err := countLines(threadFile(t.Home, t.ThreadID))
		if err != nil {
			return keep(t, in, untouched, "read the thread: "+err.Error())
		}
		in.SinceLines = &since
	}
	in.Rerun, in.Steered, in.Owner = t.Rerun, false, os.Getpid()
	in.State, in.Reason, in.UpdatedAt = StatePending, "", now()
	if err := save(t.Home, in); err != nil {
		return keep(t, in, untouched, "keep the input: "+err.Error())
	}

	profile, controls := t.profileInput()
	workerExec := 0
	if t.Profile {
		workerExec = WorkerExec
	}
	images := t.Images
	if images == nil || t.Rerun {
		images = []json.RawMessage{}
	}
	files, err := writeTurnFiles(t.Home, childInput{Text: t.Text, Route: t.Route, Images: images, Rerun: t.Rerun, ConfigRoot: t.Root, Client: t.Client, Profile: profile, ThreadControls: controls, WorkerExec: workerExec})
	if err != nil {
		return keep(t, in, untouched, "write the turn files: "+err.Error())
	}
	// detached: a saved turn's runner waits for its background commands
	// after the attempt returns; its turn files and stdin are closed once
	// it exits.
	detached := false
	defer func() {
		if !detached {
			files.remove()
		}
	}()
	if t.Files != nil {
		t.Files(files.steer)
	}

	stdinR, stdinW, err := os.Pipe()
	if err != nil {
		return keep(t, in, untouched, err.Error())
	}
	defer func() {
		if !detached {
			stdinW.Close()
		}
	}()
	cmd := exec.Command(t.Runner,
		"--root", t.Root, "engine", "chat-turn",
		"--thread", t.ThreadID,
		"--input", files.input,
		"--steer-file", files.steer,
		"--run-lease-fd", "3",
		"--protocol", strconv.Itoa(Protocol))
	cmd.Dir = t.Root
	cmd.Env = runnerEnv(t)
	cmd.Stdin = stdinR
	cmd.ExtraFiles = []*os.File{lease} // descriptor 3
	stderr := &tail{}
	cmd.Stderr = stderr
	stdout, err := cmd.StdoutPipe()
	if err != nil {
		stdinR.Close()
		return keep(t, in, untouched, err.Error())
	}
	prepare(cmd)
	if err := cmd.Start(); err != nil {
		stdinR.Close()
		return keep(t, in, untouched, "start the runner: "+err.Error())
	}
	stdinR.Close()
	if t.Started != nil {
		t.Started(cmd.Process.Pid)
	}

	lines := make(chan []byte)
	readDone := make(chan struct{})
	go func() {
		defer close(readDone)
		defer close(lines)
		r := bufio.NewReader(stdout)
		for {
			b, err := r.ReadBytes('\n')
			if len(b) > 0 {
				lines <- b
			}
			if err != nil {
				return
			}
		}
	}()
	// stop ends the runner and reaps it; the reader then sees the end.
	stop := func() {
		kill(cmd)
		// Until the output ends: a child forked during a kill holds it.
		ended := make(chan struct{})
		go func() {
			for {
				select {
				case <-ended:
					return
				case <-time.After(200 * time.Millisecond):
					kill(cmd)
				}
			}
		}()
		for range lines {
		}
		<-readDone
		close(ended)
		_ = cmd.Wait()
	}

	g, reason := check(ctx, t, lines, stdinW)
	switch g {
	case gateRefused:
		stop()
		return keep(t, in, untouched, "the runner refused the turn before it ran anything: "+withStderr(reason, stderr))
	case gateCancelled:
		stop()
		return keep(t, in, untouched, "cancelled before the runner started the turn")
	case gateUnchecked:
		stop()
		return keep(t, in, StateAmbiguous, "the runner may have started without the compatibility check: "+withStderr(reason, stderr))
	}
	var (
		persisted bool
		done      *finished
		cancelled <-chan struct{} = ctx.Done()
		grace     <-chan time.Time
		// closed: thread-control calls get turn_ended from now on (the turn
		// is cancelled, or its runner reported the outcome).
		closed  bool
		writeMu sync.Mutex
		calls   sync.WaitGroup
	)
	reply := func(id uint64, output json.RawMessage) {
		line, _ := json.Marshal(map[string]any{"id": id, "output": output})
		writeMu.Lock()
		defer writeMu.Unlock()
		_, _ = stdinW.Write(append(line, '\n'))
	}
	refusal := func(code, message string) json.RawMessage {
		out, _ := json.Marshal(map[string]any{"ok": false, "error": map[string]string{"code": code, "message": message}})
		return out
	}
relay:
	for {
		select {
		case raw, ok := <-lines:
			if !ok {
				break relay
			}
			line, isPersisted, known := parseLine(raw)
			switch {
			case isPersisted:
				persisted = true
				break relay
			case !known || line.Hello != nil || line.Refused != nil:
			case line.ToolCall != nil:
				call := *line.ToolCall
				switch {
				case t.ToolCall == nil:
					// Ordinary turns have no thread controls: refuse the
					// call.
					reply(call.ID, refusal("orchestrator_unavailable", "This coordinator runs no thread controls"))
				case closed:
					reply(call.ID, refusal("turn_ended", "This turn has ended; its thread controls are closed"))
				default:
					// Run once, never again: the runner sends each call once.
					calls.Add(1)
					go func() {
						defer calls.Done()
						reply(call.ID, t.ToolCall(call.Tool, call.Input))
					}()
				}
			case line.Event != nil:
				var f finished
				if json.Unmarshal(line.Event, &f) == nil && f.Type == "turn_finished" {
					done = &f
					closed = true
				}
				if t.Emit != nil {
					t.Emit(line.Event)
				}
			}
		case <-cancelled:
			cancelled = nil
			closed = true
			interrupt(cmd)
			grace = time.After(t.CancelGrace)
		case <-grace:
			kill(cmd)
			grace = nil
		}
	}
	// A call already running answers first; its effect stays either way.
	calls.Wait()
	if persisted {
		// The runner closed its copy of the lease before "persisted"; it
		// may still wait for its background commands, with its stdin held
		// open until it exits (stdinHeldLine). A caller's lease stays held
		// (its delivery hold).
		if own != nil {
			releaseLease(own)
			own = nil
		}
		reap := func() {
			for range lines {
			}
			<-readDone
			_ = cmd.Wait()
		}
		if t.Detach == nil {
			reap()
			return saved(t, in, done)
		}
		detached = true
		exited := make(chan struct{})
		go func() {
			reap()
			stdinW.Close()
			files.remove()
			close(exited)
		}()
		t.Detach(func() { kill(cmd) }, exited)
		return saved(t, in, done)
	}
	stdinW.Close()
	stop()
	if done != nil {
		// Protocol 2: turn_finished comes only once the turn is on disk.
		return saved(t, in, done)
	}
	// The runner got the go and stopped without a saved outcome: it has
	// shown it speaks this protocol, so it reconciles the thread, still
	// under this attempt's lease.
	rec, err := reconcileLocked(context.WithoutCancel(ctx), t, in, lease)
	out := settle(t, in, rec, err, t.Rerun)
	if s := stderr.lines(3); s != "" && out.Result != Saved {
		out.Reason += " (the runner stopped: " + s + ")"
	}
	return out
}

// saved ends an attempt whose turn the runner saved. A failed turn keeps
// the input as recorded (its message is saved without an answer), for an
// explicit rerun.
func saved(t Turn, in Input, f *finished) Outcome {
	if f != nil && f.Status.Status == "failed" {
		out := keep(t, in, StateRecorded, "the turn failed: "+f.Status.Message)
		out.Status = "failed"
		return out
	}
	out := Outcome{Result: Saved}
	if f != nil {
		out.Status, out.FinalText = f.Status.Status, f.FinalText
		if f.Status.Message != "" {
			out.Reason = f.Status.Message
		}
	}
	if err := remove(t.Home, in.ID); err != nil {
		out.Reason = strings.TrimSpace(out.Reason + " (the saved input could not be removed: " + err.Error() + ")")
		out.Input = in.ID
	}
	return out
}

func withStderr(reason string, stderr *tail) string {
	if s := stderr.lines(5); s != "" {
		return reason + ": " + s
	}
	return reason
}

// check waits for the runner's answer and writes the go when it speaks
// this protocol.
func check(ctx context.Context, t Turn, lines <-chan []byte, stdin io.Writer) (gate, string) {
	timeout := time.NewTimer(t.HelloTimeout)
	defer timeout.Stop()
	for {
		select {
		case <-ctx.Done():
			return gateCancelled, ""
		case <-timeout.C:
			return gateRefused, "it did not answer the check in time"
		case raw, ok := <-lines:
			if !ok {
				return gateRefused, "it exited before it answered the check"
			}
			line, isPersisted, known := parseLine(raw)
			switch {
			case isPersisted || line.Event != nil || line.ToolCall != nil:
				return gateUnchecked, "it wrote a turn line before its hello"
			case !known:
				continue
			case line.Refused != nil:
				return gateRefused, line.Refused.Reason
			case line.Hello.Protocol != Protocol:
				return gateRefused, fmt.Sprintf("it speaks child protocol %d, this coordinator %d", line.Hello.Protocol, Protocol)
			}
			if ctx.Err() != nil {
				return gateCancelled, ""
			}
			both := append(append([]byte(nil), goLine...), stdinHeldLine...)
			n, err := stdin.Write(both)
			switch {
			case err == nil && n == len(both):
				return gateAccepted, ""
			case nothingWritten(n, err):
				return gateRefused, "it went away before the go"
			default:
				return gateUnchecked, fmt.Sprintf("the go may not have been written whole (%d of %d bytes): %v", n, len(both), err)
			}
		}
	}
}

type turnFiles struct{ input, steer string }

func (f turnFiles) remove() {
	_ = os.Remove(f.input)
	_ = os.Remove(f.steer)
}

// writeTurnFiles writes the runner's input and an empty steer file, both
// 0600 and new, under $ZDX_HOME/run/go-turns.
func writeTurnFiles(home string, input childInput) (turnFiles, error) {
	dir := filepath.Join(home, "run", "go-turns")
	if err := os.MkdirAll(dir, 0o700); err != nil {
		return turnFiles{}, err
	}
	name, err := newID()
	if err != nil {
		return turnFiles{}, err
	}
	files := turnFiles{input: filepath.Join(dir, name+".input.json"), steer: filepath.Join(dir, name+".steer.jsonl")}
	data, err := json.Marshal(input)
	if err != nil {
		return turnFiles{}, err
	}
	for path, content := range map[string][]byte{files.input: data, files.steer: nil} {
		f, err := os.OpenFile(path, os.O_WRONLY|os.O_CREATE|os.O_EXCL, 0o600)
		if err != nil {
			files.remove()
			return turnFiles{}, err
		}
		_, werr := f.Write(content)
		if cerr := f.Close(); werr == nil {
			werr = cerr
		}
		if werr != nil {
			files.remove()
			return turnFiles{}, werr
		}
	}
	return files, nil
}
