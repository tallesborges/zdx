// Package source fetches what the monitor shows. Views come from the
// engine socket while it answers, else from `zdx views --local`, which
// builds them from files on disk without waiting on the socket and changes
// nothing there (no index sync, cache write, or marker cleanup).
// Subscription quotas are read here directly (shared quota
// package: oauth.json read-only, then each provider over HTTPS), with or
// without the service. Service state is read here with the shared service
// package (as `zdx service status --json --observe`), scheduler jobs from
// their read-only CLI JSON (`zdx jobs list --scheduler --json`). Logs are read from the rolling log files. Besides Config tab
// edits (`zdx config set-setting|reset-setting`), confirmed actions are a
// job run (StartJobRun) and on-demand Eval start/stop (ControlEval).
package source

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"os"
	"os/exec"
	"strings"
	"sync"
	"time"

	"github.com/tallesborges/zdx/apps/monitor/internal/data"
	"github.com/tallesborges/zdx/apps/monitor/internal/wire"
	"github.com/tallesborges/zdx/apps/shared/quota"
	"github.com/tallesborges/zdx/apps/shared/service"
	"github.com/tallesborges/zdx/apps/shared/version"
)

// Origin says where a view answer came from.
type Origin string

const (
	// OriginSocket: the running engine service answered.
	OriginSocket Origin = "socket"
	// OriginLocal: `zdx views --local` built the view from files on disk,
	// in its own process, without changing them: a local snapshot with no
	// live engine state; index-backed lists are as of the last index sync.
	OriginLocal Origin = "local"
	// OriginDirect: the monitor read it itself (subscription quotas).
	OriginDirect Origin = "direct"
)

// CLITimeout bounds one CLI call.
const CLITimeout = 60 * time.Second

// SocketViewTimeout bounds one view over the socket once its status check
// answered, so a local read still fits in the fetch budget after it.
const SocketViewTimeout = 15 * time.Second

// ViewTimeout is the budget of one view fetch: the socket try, then a local
// read.
const ViewTimeout = wire.ProbeTimeout + SocketViewTimeout + 30*time.Second

// stalledFor is how long views skip a socket whose status answers but whose
// view did not.
const stalledFor = 30 * time.Second

// maxCLIOutput bounds what the monitor reads from one CLI call.
const maxCLIOutput = 32 << 20

// Config is what a Source needs.
type Config struct {
	// Root is the project root passed to the CLI (`zdx --root`).
	Root string
	// Home is the ZDX home ($ZDX_HOME) the monitor reads.
	Home string
	// Zdx is the engine binary for CLI calls.
	Zdx string
	// ZdxVersion is an explicit zdx version (--zdx-version) for provider
	// requests; empty means the build-time version (shared/version).
	ZdxVersion string
	// Quota overrides the quota fetch's HTTP client, endpoints, environment,
	// and clock (tests). Home and Version always come from this Config.
	Quota quota.Options
}

// Source is the production backend.
type Source struct {
	cfg    Config
	client *wire.Client

	// mu guards the socket's last known state, shared by concurrent
	// fetches.
	mu sync.Mutex
	// down: the last status check or view got no usable answer. Views then
	// go local at once; the next status check that answers clears it.
	down bool
	// stalledUntil: a view got no answer although status did; views go
	// local until then.
	stalledUntil time.Time

	// children counts the zdx children started and not yet reaped; stuck
	// counts those among them that were killed and still had not exited
	// after reapGrace. Guarded by mu.
	children, stuck int
	// wait reaps one child; nil means cmd.Wait (tests replace it).
	wait func(*exec.Cmd) error
}

// maxChildren bounds the zdx children one monitor has started and not yet
// reaped. Each fetch key runs one at a time, so a healthy monitor stays far
// below it; it only binds when killed children do not exit.
const maxChildren = 10

// reapGrace is how long a fetch waits for a cancelled or timed-out child to
// exit before it reports the child as left running and returns.
const reapGrace = 3 * time.Second

// reserve counts one more child, or explains why none may start.
func (s *Source) reserve(what string) error {
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.children >= maxChildren {
		return fmt.Errorf("zdx %s: not started: %d zdx processes this monitor started have not exited yet (%d killed and still running)", what, s.children, s.stuck)
	}
	s.children++
	return nil
}

// New returns a Source for cfg.
func New(cfg Config) *Source {
	return &Source{cfg: cfg, client: wire.NewClient(SocketPath(cfg.Home))}
}

// SocketPath is the engine socket of a ZDX home.
func SocketPath(home string) string { return wire.SocketPath(home) }

// Config returns the source's settings.
func (s *Source) Config() Config { return s.cfg }

// Status asks the service for its status (within wire.ProbeTimeout) and
// records whether the socket answers.
func (s *Source) Status(ctx context.Context) (*wire.StatusReport, error) {
	report, err := s.client.Status(ctx)
	if ctx.Err() == nil {
		s.mu.Lock()
		s.down = err != nil
		s.mu.Unlock()
	}
	return report, err
}

// local reports whether views skip the socket now.
func (s *Source) local() bool {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.down || time.Now().Before(s.stalledUntil)
}

// View runs one view and returns its body and where it came from: the
// socket while it answers, else a local read. A refusal the service
// answered with is the answer; it is never retried locally.
func (s *Source) View(ctx context.Context, v wire.View) (wire.Output, Origin, error) {
	if !s.local() {
		sctx, cancel := context.WithTimeout(ctx, wire.ProbeTimeout+SocketViewTimeout)
		out, err := s.client.View(sctx, v)
		cancel()
		if err == nil || !wire.Unreachable(err) || ctx.Err() != nil {
			return out, OriginSocket, err
		}
		var unsupported *wire.ErrUnsupported
		s.mu.Lock()
		switch {
		case errors.As(err, &unsupported):
			// The service answered status but lacks this view (an older
			// build): read this one locally, keep the socket for the rest.
		case errors.Is(err, wire.ErrViewStalled):
			s.stalledUntil = time.Now().Add(stalledFor)
		default:
			s.down = true
		}
		s.mu.Unlock()
	}
	out, err := s.localView(ctx, v)
	return out, OriginLocal, err
}

func (s *Source) localView(ctx context.Context, v wire.View) (wire.Output, error) {
	line, err := v.Encode()
	if err != nil {
		return wire.Output{}, err
	}
	stdout, err := s.run(ctx, line, "--root", s.cfg.Root, "views", "--local", "--file", "-")
	if err != nil {
		return wire.Output{}, err
	}
	return wire.DecodeViewReply(bytes.TrimSpace(stdout), v.Op)
}

// run runs the engine binary with this home and returns stdout. A non-zero
// exit is an error that carries the last stderr line.
func (s *Source) run(ctx context.Context, stdin []byte, args ...string) ([]byte, error) {
	if s.cfg.Zdx == "" {
		return nil, errors.New("no zdx binary (pass --zdx or put zdx on PATH)")
	}
	ctx, cancel := context.WithTimeout(ctx, CLITimeout)
	defer cancel()
	cmd := exec.CommandContext(ctx, s.cfg.Zdx, args...)
	cmd.Env = childEnv(os.Environ(), s.cfg.Home)
	cmd.WaitDelay = 2 * time.Second
	ownGroup(cmd)
	if stdin != nil {
		cmd.Stdin = bytes.NewReader(stdin)
	}
	var stdout, stderr limitedBuffer
	stdout.limit, stderr.limit = maxCLIOutput, 64<<10
	cmd.Stdout, cmd.Stderr = &stdout, &stderr
	what := strings.Join(args, " ")
	if err := s.reserve(what); err != nil {
		return nil, err
	}
	if err := cmd.Start(); err != nil {
		s.mu.Lock()
		s.children--
		s.mu.Unlock()
		return nil, fmt.Errorf("zdx %s: %w", what, err)
	}
	wait := s.wait
	if wait == nil {
		wait = (*exec.Cmd).Wait
	}
	done := make(chan error, 1)
	var reaped, abandoned bool // guarded by s.mu
	go func() {
		err := wait(cmd)
		s.mu.Lock()
		reaped = true
		s.children--
		if abandoned {
			s.stuck--
		}
		s.mu.Unlock()
		done <- err
	}()
	var err error
	select {
	case err = <-done:
	case <-ctx.Done():
		// The context's Cancel kills the child's group; give it reapGrace
		// to exit, then leave it to the reaper above and say so.
		select {
		case err = <-done:
		case <-time.After(reapGrace):
			s.mu.Lock()
			left := !reaped
			if left {
				abandoned = true
				s.stuck++
			}
			s.mu.Unlock()
			if left {
				return nil, fmt.Errorf("zdx %s: %w; pid %d was killed and has not exited yet", what, ctx.Err(), cmd.Process.Pid)
			}
			err = <-done
		}
	}
	if stdout.over {
		return nil, fmt.Errorf("zdx %s: output over %d bytes", args[0], maxCLIOutput)
	}
	if err != nil {
		if ctx.Err() != nil {
			return nil, fmt.Errorf("zdx %s: %w", strings.Join(args, " "), ctx.Err())
		}
		return nil, fmt.Errorf("zdx %s: %w: %s", strings.Join(args, " "), err, lastLine(stderr.String()))
	}
	return stdout.Bytes(), nil
}

// childEnv is env with ZDX_HOME set to home, so the child reads the same
// home as the monitor.
func childEnv(env []string, home string) []string {
	out := make([]string, 0, len(env)+1)
	for _, kv := range env {
		if !strings.HasPrefix(kv, "ZDX_HOME=") {
			out = append(out, kv)
		}
	}
	return append(out, "ZDX_HOME="+home)
}

func lastLine(s string) string {
	lines := strings.Split(strings.TrimSpace(s), "\n")
	return strings.TrimSpace(lines[len(lines)-1])
}

type limitedBuffer struct {
	bytes.Buffer
	limit int
	over  bool
}

func (b *limitedBuffer) Write(p []byte) (int, error) {
	if b.Len()+len(p) > b.limit {
		b.over = true
		return 0, io.ErrShortWrite
	}
	return b.Buffer.Write(p)
}

func decode[T any](body []byte, what string) (T, error) {
	var v T
	if err := json.Unmarshal(body, &v); err != nil {
		return v, fmt.Errorf("decode %s: %w", what, err)
	}
	return v, nil
}

// Services reads what `zdx service status --json --observe` prints, in
// process with the shared service package: launchd and PID-file state
// without the engine, so a stopped engine still shows. Observing leaves a
// stale PID file in place (plain `zdx service status` removes it).
func (s *Source) Services(ctx context.Context) (data.ServiceStatus, error) {
	h := service.FromEnv()
	h.ZdxHome, h.Observe = s.cfg.Home, true
	out, err := service.EncodeJSON(h.Report(), false)
	if err != nil {
		return data.ServiceStatus{}, err
	}
	status, err := decode[data.ServiceStatus](out, "service status")
	// The Eval row can be unknown without making the launchd rows stale.
	status.Eval, _ = h.EvalStatus(ctx)
	return status, err
}

func (s *Source) ControlEval(ctx context.Context, seen service.EvalState) (service.EvalState, error) {
	h := service.FromEnv()
	h.ZdxHome = s.cfg.Home
	if seen.Action() == "start" {
		return h.StartEval(ctx, s.cfg.Zdx, 0, false)
	}
	return h.StopEval(ctx, seen)
}

// Jobs runs `zdx jobs list --scheduler --json --observe`. `--observe`
// leaves a stale scheduler PID file in place; it still reads as stopped.
func (s *Source) Jobs(ctx context.Context) (data.SchedulerJobs, error) {
	out, err := s.run(ctx, nil, "jobs", "list", "--scheduler", "--json", "--observe")
	if err != nil {
		return data.SchedulerJobs{}, err
	}
	return decode[data.SchedulerJobs](out, "scheduler jobs")
}

// Snapshot is the `monitor_snapshot` view.
func (s *Source) Snapshot(ctx context.Context) (data.Snapshot, Origin, error) {
	return viewAs[data.Snapshot](ctx, s, wire.View{Op: wire.ViewMonitorSnapshot})
}

// ActiveAgents is the `active_agents` view.
func (s *Source) ActiveAgents(ctx context.Context) ([]data.Agent, Origin, error) {
	return viewAs[[]data.Agent](ctx, s, wire.View{Op: wire.ViewActiveAgents})
}

// Threads is the `threads_list` view (`all` or `workers`).
func (s *Source) Threads(ctx context.Context, kind string) (data.ThreadList, Origin, error) {
	return viewAs[data.ThreadList](ctx, s, wire.View{Op: wire.ViewThreadsList, Kind: &kind})
}

// Thread is the `thread_view` view, with `after` for a delta. SourceID is
// the reply's `source_id`, else the requested id.
func (s *Source) Thread(ctx context.Context, id string, after *uint64) (data.Thread, Origin, error) {
	v := wire.View{Op: wire.ViewThreadView, ThreadID: &id, After: after}
	out, origin, err := s.View(ctx, v)
	if err != nil {
		return data.Thread{}, origin, err
	}
	th, err := decode[data.Thread](out.Body, v.Op)
	th.SourceID = id
	if out.SourceID != nil {
		th.SourceID = *out.SourceID
	}
	return th, origin, err
}

// ThreadContext is the `thread_context` view: one thread file's tail, so it
// is asked for the selected thread only.
func (s *Source) ThreadContext(ctx context.Context, id string) (data.ThreadContext, Origin, error) {
	return viewAs[data.ThreadContext](ctx, s, wire.View{Op: wire.ViewThreadContext, ThreadID: &id})
}

// Trajectory is the `thread_trajectory` view.
func (s *Source) Trajectory(ctx context.Context, id string) (data.Trajectory, Origin, error) {
	return viewAs[data.Trajectory](ctx, s, wire.View{Op: wire.ViewThreadTrajectory, ThreadID: &id})
}

// Usage is the `usage_report` view.
func (s *Source) Usage(ctx context.Context, days uint32) (data.Usage, Origin, error) {
	return viewAs[data.Usage](ctx, s, wire.View{Op: wire.ViewUsageReport, Days: &days})
}

// Quotas fetches every provider account's quota: slow, one network call per
// account. It needs no service. An unknown zdx version, an unreadable
// oauth.json, or a cancelled fetch is an error, never an empty list; a
// failed account is a row with its reason.
func (s *Source) Quotas(ctx context.Context) ([]data.Subscription, Origin, error) {
	v, err := version.Resolve(s.cfg.ZdxVersion)
	if err != nil {
		return nil, OriginDirect, err
	}
	o := s.cfg.Quota
	o.Home, o.Version = s.cfg.Home, v
	snap, err := quota.Fetch(ctx, o)
	if err != nil {
		return nil, OriginDirect, err
	}
	return quota.Subscriptions(snap), OriginDirect, nil
}

// QuotaHistory is the daily use of each quota window over the last 7 days,
// from the quota history the jobs scheduler keeps under the home. A missing
// file is no history.
func (s *Source) QuotaHistory(now time.Time) ([]data.QuotaHistory, error) {
	const days = 7
	// One day more, so the first day's share has an earlier reading.
	samples, err := quota.ReadHistory(quota.HistoryPath(s.cfg.Home), now.Add(-(days+1)*24*time.Hour))
	if err != nil {
		return nil, err
	}
	return quota.DailyHistory(samples, now, days), nil
}

// Picker runs `zdx helper` for the catalog model picker of root. While the
// socket does not answer it runs `zdx helper --local`: built here, never
// through the service, with the root's config bounded to 2 s (a config that
// does not load is the picker's config error, never a guessed model).
func (s *Source) Picker(ctx context.Context, root string) (data.Picker, error) {
	req, err := json.Marshal(map[string]string{"op": "catalog", "kind": "picker", "root": root, "scope": "general"})
	if err != nil {
		return data.Picker{}, err
	}
	args := []string{"helper", "--file", "-"}
	if s.local() {
		args = []string{"helper", "--local", "--file", "-"}
	}
	out, err := s.run(ctx, req, args...)
	if err != nil {
		return data.Picker{}, err
	}
	reply, err := decode[struct {
		Body data.Picker `json:"body"`
	}](out, "model picker")
	return reply.Body, err
}

// SettingChange is one change of a model setting.
type SettingChange struct {
	Key string
	// Value is the new value; nil resets the key in the target file.
	Value *string
	// Workspace is the workspace root whose overlay is written; empty
	// writes the global config.
	Workspace string
	DryRun    bool
}

// ChangeSetting runs `zdx config set-setting|reset-setting --json`: Rust
// checks the change, writes it, and reports where it applies.
func (s *Source) ChangeSetting(ctx context.Context, ch SettingChange) (data.ChangeOutcome, error) {
	args := []string{"config", "reset-setting", ch.Key}
	if ch.Value != nil {
		args = []string{"config", "set-setting", ch.Key, *ch.Value}
	}
	if ch.Workspace == "" {
		args = append(args, "--global")
	} else {
		args = append(args, "--workspace", ch.Workspace)
	}
	if ch.DryRun {
		args = append(args, "--dry-run")
	}
	out, err := s.run(ctx, nil, append(args, "--json")...)
	if err != nil {
		return data.ChangeOutcome{}, err
	}
	return decode[data.ChangeOutcome](out, "setting change")
}

// Workspaces is the `workspaces` view.
func (s *Source) Workspaces(ctx context.Context) (data.Workspaces, Origin, error) {
	return viewAs[data.Workspaces](ctx, s, wire.View{Op: wire.ViewWorkspaces})
}

func viewAs[T any](ctx context.Context, s *Source, v wire.View) (T, Origin, error) {
	out, origin, err := s.View(ctx, v)
	if err != nil {
		var zero T
		return zero, origin, err
	}
	body, err := decode[T](out.Body, v.Op)
	return body, origin, err
}
