// Package cli is `zdx-go coordinator`, an opt-in first slice of a Go
// engine coordinator (package coordinator). Nothing in zdx execs it, and it
// changes no running service.
//
// Usage:
//
//	zdx-go coordinator [--root ROOT] turn --thread ID [--runner PATH] [--client service|chat|zdit] -p TEXT
//	zdx-go coordinator turn --retry INPUT [--runner PATH] [--rerun]
//	zdx-go coordinator reconcile INPUT [--runner PATH]
//	zdx-go coordinator inputs
//	zdx-go coordinator discard INPUT
//	zdx-go coordinator [--root ROOT] serve [--runner PATH]
//	zdx-go coordinator check [--runner PATH]
//
// `serve` answers the home's engine socket ($ZDX_HOME/run/engine.sock) for
// ordinary chat and zdit turns (status, submit, subscribe, cancel,
// catalog, update_thread, and the thread views; package coordinator Server)
// until SIGINT or SIGTERM. ROOT is the views root. It refuses to start while an
// engine service runs on the home, and writes run/engine.pid, so `zdx engine
// serve` refuses while it runs.
//
// The ZDX home is $ZDX_HOME, else ~/.zdx. The runner is --runner, else
// $ZDX_COORDINATOR_RUNNER (for a retry or reconcile, else the input's own):
// an absolute path, never looked up on PATH.
//
// `turn` prints one JSON line per agent event ({"event": …}), then one
// {"outcome": …} line; `reconcile` prints the outcome line only. Exit
// status: 0 saved, 3 not started (kept; --retry sends it as a new message),
// 5 recorded (kept; its message is saved without an answer, and --retry
// --rerun answers it again), 4 ambiguous (kept; reconcile it, or discard
// it), 2 invalid or refused request (nothing kept or changed), 1 other
// error. `inputs` prints one JSON line per kept input.
//
// `check` runs the checks `serve` runs before it takes the socket (the
// runner pinned through symlinks, its child protocol and worker exec
// contract, every relayed operation) against an empty temporary home, and
// prints the pinned runner: exit 0 when `serve` would accept it, 1 when not.
// It reads and changes nothing of $ZDX_HOME; installing a generation runs it
// first (`zdx-go service generations stage`).
package cli

import (
	"context"
	"encoding/json"
	"errors"
	"flag"
	"fmt"
	"io"
	"os"
	"os/signal"
	"path/filepath"
	"syscall"

	"github.com/tallesborges/zdx/apps/coordinator"
)

// RunnerEnv names the pinned runner when --runner is absent.
const RunnerEnv = "ZDX_COORDINATOR_RUNNER"

// Main runs `zdx-go coordinator ARGS` and returns the exit code.
func Main(args []string) int {
	ctx, stop := signal.NotifyContext(context.Background(), os.Interrupt, syscall.SIGTERM)
	defer stop()
	return run(ctx, args, os.Stdout, os.Stderr, os.LookupEnv)
}

func home(lookup func(string) (string, bool)) (string, error) {
	if h, ok := lookup("ZDX_HOME"); ok && h != "" {
		return filepath.Abs(h)
	}
	if h, ok := lookup("HOME"); ok && h != "" {
		return filepath.Join(h, ".zdx"), nil
	}
	return "", errors.New("ZDX_HOME and HOME are unset")
}

func run(ctx context.Context, args []string, stdout, stderr io.Writer, lookup func(string) (string, bool)) int {
	global := flag.NewFlagSet("coordinator", flag.ContinueOnError)
	global.SetOutput(stderr)
	root := global.String("root", "", "config root (default: the current directory)")
	if err := global.Parse(args); err != nil {
		return 2
	}
	rest := global.Args()
	if len(rest) == 0 {
		fmt.Fprintln(stderr, "usage: zdx-go coordinator [--root ROOT] <turn|inputs> ARGS")
		return 2
	}
	zdxHome, err := home(lookup)
	if err != nil {
		fmt.Fprintln(stderr, "zdx-go coordinator:", err)
		return 1
	}
	switch rest[0] {
	case "inputs":
		inputs, err := coordinator.Inputs(zdxHome)
		enc := json.NewEncoder(stdout)
		for _, in := range inputs {
			_ = enc.Encode(in)
		}
		if err != nil {
			fmt.Fprintln(stderr, "zdx-go coordinator:", err)
			return 1
		}
		return 0
	case "turn":
		return turn(ctx, rest[1:], *root, zdxHome, stdout, stderr, lookup)
	case "reconcile":
		return reconcile(ctx, rest[1:], zdxHome, stdout, stderr, lookup)
	case "serve":
		fs := flag.NewFlagSet("serve", flag.ContinueOnError)
		fs.SetOutput(stderr)
		runner := fs.String("runner", "", "absolute path of the pinned zdx runner (default $"+RunnerEnv+")")
		if err := fs.Parse(rest[1:]); err != nil {
			return 2
		}
		if *runner == "" {
			*runner, _ = lookup(RunnerEnv)
		}
		return serve(ctx, zdxHome, *root, *runner, stderr)
	case "check":
		fs := flag.NewFlagSet("check", flag.ContinueOnError)
		fs.SetOutput(stderr)
		runner := fs.String("runner", "", "absolute path of the zdx runner to check (default $"+RunnerEnv+")")
		if err := fs.Parse(rest[1:]); err != nil {
			return 2
		}
		if *runner == "" {
			*runner, _ = lookup(RunnerEnv)
		}
		return check(ctx, *runner, stdout, stderr)
	case "discard":
		if len(rest) != 2 {
			fmt.Fprintln(stderr, "usage: zdx-go coordinator discard INPUT")
			return 2
		}
		if err := coordinator.Discard(zdxHome, rest[1]); err != nil {
			fmt.Fprintln(stderr, "zdx-go coordinator:", err)
			return 2
		}
		return 0
	}
	fmt.Fprintf(stderr, "zdx-go coordinator: unknown command %q\n", rest[0])
	return 2
}

// check runs Server.Prepare on an empty temporary home and views root.
func check(ctx context.Context, runner string, stdout, stderr io.Writer) int {
	if runner == "" || !filepath.IsAbs(runner) {
		fmt.Fprintf(stderr, "zdx-go coordinator: check needs an absolute runner: pass --runner or set $%s\n", RunnerEnv)
		return 2
	}
	tmp, err := os.MkdirTemp("", "zdx-coordinator-check-")
	if err != nil {
		fmt.Fprintln(stderr, "zdx-go coordinator:", err)
		return 1
	}
	defer os.RemoveAll(tmp)
	s := &coordinator.Server{Home: filepath.Join(tmp, "home"), Runner: runner, Root: tmp}
	if err := os.Mkdir(s.Home, 0o700); err != nil {
		fmt.Fprintln(stderr, "zdx-go coordinator:", err)
		return 1
	}
	if err := s.Prepare(ctx); err != nil {
		fmt.Fprintln(stderr, "zdx-go coordinator:", err)
		return 1
	}
	fmt.Fprintf(stdout, "runner %s serves this coordinator (child protocol %d, worker exec %d)\n", s.Runner, coordinator.Protocol, coordinator.WorkerExec)
	return 0
}

func turn(ctx context.Context, args []string, root, zdxHome string, stdout, stderr io.Writer, lookup func(string) (string, bool)) int {
	fs := flag.NewFlagSet("turn", flag.ContinueOnError)
	fs.SetOutput(stderr)
	thread := fs.String("thread", "", "thread id")
	text := fs.String("p", "", "the message")
	runner := fs.String("runner", "", "absolute path of the pinned zdx runner (default $"+RunnerEnv+")")
	client := fs.String("client", "service", "instruction layer: service, chat, or zdit")
	retry := fs.String("retry", "", "send a kept input again")
	rerun := fs.Bool("rerun", false, "with --retry of a recorded input: answer its saved message again (tools may run twice)")
	if err := fs.Parse(args); err != nil {
		return 2
	}
	if *runner == "" {
		*runner, _ = lookup(RunnerEnv)
	}
	if root == "" {
		var err error
		if root, err = os.Getwd(); err != nil {
			fmt.Fprintln(stderr, "zdx-go coordinator:", err)
			return 1
		}
	}
	root, _ = filepath.Abs(root)
	enc := json.NewEncoder(stdout)
	enc.SetEscapeHTML(false)
	t := coordinator.Turn{
		Home: zdxHome, Root: root, ThreadID: *thread, Text: *text, Client: *client, Runner: *runner,
		Emit: func(ev json.RawMessage) { _ = enc.Encode(map[string]json.RawMessage{"event": ev}) },
	}
	var out coordinator.Outcome
	var err error
	if *retry != "" {
		out, err = coordinator.Retry(ctx, t, *retry, *rerun)
	} else {
		if *runner == "" {
			fmt.Fprintf(stderr, "zdx-go coordinator: no runner: pass --runner or set $%s\n", RunnerEnv)
			return 2
		}
		out, err = coordinator.Run(ctx, t)
	}
	if err != nil {
		fmt.Fprintln(stderr, "zdx-go coordinator:", err)
		return 2
	}
	return report(enc, stderr, out)
}

func reconcile(ctx context.Context, args []string, zdxHome string, stdout, stderr io.Writer, lookup func(string) (string, bool)) int {
	fs := flag.NewFlagSet("reconcile", flag.ContinueOnError)
	fs.SetOutput(stderr)
	runner := fs.String("runner", "", "absolute path of the zdx runner that reconciles (default $"+RunnerEnv+", else the input's)")
	if len(args) == 0 {
		fmt.Fprintln(stderr, "usage: zdx-go coordinator reconcile INPUT [--runner PATH]")
		return 2
	}
	id := args[0]
	if err := fs.Parse(args[1:]); err != nil {
		return 2
	}
	if *runner == "" {
		*runner, _ = lookup(RunnerEnv)
	}
	out, err := coordinator.Reconcile(ctx, coordinator.Turn{Home: zdxHome, Runner: *runner}, id)
	if err != nil {
		fmt.Fprintln(stderr, "zdx-go coordinator:", err)
		return 2
	}
	enc := json.NewEncoder(stdout)
	enc.SetEscapeHTML(false)
	return report(enc, stderr, out)
}

// report prints the outcome line and says what to do with a kept input.
func report(enc *json.Encoder, stderr io.Writer, out coordinator.Outcome) int {
	_ = enc.Encode(map[string]coordinator.Outcome{"outcome": out})
	switch out.Result {
	case coordinator.Saved:
		return 0
	case coordinator.NotStarted:
		fmt.Fprintf(stderr, "zdx-go coordinator: the turn did not start: %s\nThe message is kept as input %s; send it again with: zdx-go coordinator turn --retry %s\n", out.Reason, out.Input, out.Input)
		return 3
	case coordinator.Recorded:
		fmt.Fprintf(stderr, "zdx-go coordinator: %s\nInput %s is kept; answer the saved message again with: zdx-go coordinator turn --retry %s --rerun\n", out.Reason, out.Input, out.Input)
		return 5
	default:
		fmt.Fprintf(stderr, "zdx-go coordinator: what happened to the turn is unknown: %s\nInput %s is kept; reconcile it with a runner that can (zdx-go coordinator reconcile %s --runner PATH), or discard it\n", out.Reason, out.Input, out.Input)
		return 4
	}
}
