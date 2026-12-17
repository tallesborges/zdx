// Package cli is `zdx-go service`, the lifecycle every `zdx
// service` subcommand execs with its arguments unchanged
// (crates/zdx-cli/src/cli/commands/service.rs, GoProgram contract), so the
// flags and their help (usage) are defined here only:
//
//	zdx-go service --root ROOT <command> ARGS
//
//	install [TARGET] [--program PATH] [--generations DIR] [--force]
//	uninstall [TARGET]
//	start [TARGET]
//	stop [TARGET] [--force]
//	restart [TARGET] [--force | --queue [--thread ID] [--json]]
//	restart-peers [--force] [--json]
//	run-queued-restart [--json]
//	status [--json] [--observe]
//	logs [TARGET] [--lines N] [--err]
//	generations [--generations DIR] stage --id ID --zdx PATH --zdx-go PATH [--sign IDENTITY]
//	generations [--generations DIR] use ID | list [--json] | check | prune ID
//
// The engine service runs the Go coordinator of the install root
// --generations (default ~/.local/lib/zdx, or the installed engine's own),
// through `zdx engine launch`. A reinstall while the engine runs is refused
// when work would be lost, unless --force. A plist of the removed Rust
// engine service is installed again on the Go coordinator by `install
// engine` or `restart`.
// `generations` manages that install root (service.Stage, Use, Prune).
//
// TARGET is bot, scheduler, engine, or all (the default). After `--` every
// argument is positional, so a target is never read as a flag. Output is
// what the Rust commands printed. Only `start eval` runs zdx itself.
package cli

import (
	"context"
	"errors"
	"fmt"
	"io"
	"math"
	"os"
	"path/filepath"
	"strconv"
	"strings"

	"github.com/tallesborges/zdx/apps/shared/service"
)

const usage = `usage: zdx service <command> [ARGS]

TARGET is bot, scheduler, engine, or all (the default).

  start eval [--port N] [--no-open] [--json]
  status eval [--json]
  stop eval [--json]
      Eval runs on demand, outside launchd and all. Start opens the
      browser by default. Stop refuses active work, including judgments.

  install [TARGET] [--program PATH] [--generations DIR] [--force]
      Write the launchd plists and start the services. --program: the
      binary launchd runs, for one service (default ~/.local/bin/zdx-go for
      the bot, ~/.local/bin/zdx otherwise). With engine: --generations is
      the install root of generations the Go coordinator runs from (default:
      the installed engine's, else ~/.local/lib/zdx), and --force reinstalls
      even when the running engine has work in flight (that work is lost).
  uninstall [TARGET]
      Stop the services and remove their launchd plists.
  start [TARGET]
      Start a stopped service.
  stop [TARGET] [--force]
      Stop a service until it is started again. --force stops even when
      agent runs are active or the engine has work in flight (lost).
  restart [TARGET] [--force | --queue [--thread ID] [--json]]
      Restart a service on the installed binary. --force restarts even when
      work would be lost. --queue lets the bot restart as soon as no agent
      run is active (safe from inside an agent run); --thread names the
      thread to announce it in (default ZDX_THREAD_ID).
  restart-peers [--force] [--json]
      Restart what the bot restarts before exiting itself (/restart): the
      scheduler, plus the engine when installed.
  run-queued-restart [--json]
      Perform the queued restart once nothing would be lost (run by the bot).
  status [--json] [--observe]
      Show launchd registration and live process status. --observe changes
      nothing: a stale PID file is reported as stopped and left in place.
  logs [TARGET] [--lines N] [--err]
      Show the last N lines (default 40) of a service's stdout, or stderr
      with --err.
  generations [--generations DIR] stage --id ID --zdx PATH --zdx-go PATH [--sign IDENTITY]
  generations [--generations DIR] use ID | list [--json] | check | prune ID
      Manage the engine's install root of generations.`

// wantsHelp reports whether args ask for help: -h or --help before any
// "--", or the command "help".
func wantsHelp(args []string) bool {
	if len(args) > 0 && args[0] == "help" {
		return true
	}
	for _, a := range args {
		switch a {
		case "--":
			return false
		case "-h", "--help":
			return true
		}
	}
	return false
}

// Main runs `zdx-go service ARGS` and returns the exit code.
func Main(args []string) int {
	h := service.FromEnv()
	return Run(&h, args, os.Stdout, os.Stderr)
}

type usageError struct{ msg string }

func (e usageError) Error() string { return e.msg }

func usagef(format string, a ...any) error { return usageError{fmt.Sprintf(format, a...)} }

// flags is one subcommand's parsed arguments: at most one positional target
// and the named flags.
type flags struct {
	target string
	bools  map[string]bool
	values map[string]string
}

// parse reads args with the boolean flags bools and the value flags values.
func parse(args []string, bools, values []string, positional bool) (flags, error) {
	f := flags{target: "all", bools: map[string]bool{}, values: map[string]string{}}
	isBool := map[string]bool{}
	for _, b := range bools {
		isBool[b] = true
	}
	isValue := map[string]bool{}
	for _, v := range values {
		isValue[v] = true
	}
	seenTarget, positionalOnly := false, false
	for i := 0; i < len(args); i++ {
		a := args[i]
		if a == "--" && !positionalOnly {
			positionalOnly = true
			continue
		}
		if positionalOnly || !strings.HasPrefix(a, "--") {
			if !positional || seenTarget {
				return f, usagef("unexpected argument %q", a)
			}
			f.target, seenTarget = a, true
			continue
		}
		name, value, hasValue := strings.Cut(a[2:], "=")
		switch {
		case isBool[name] && !hasValue:
			f.bools[name] = true
		case isValue[name]:
			if !hasValue {
				if i+1 >= len(args) {
					return f, usagef("--%s needs a value", name)
				}
				i++
				value = args[i]
			}
			f.values[name] = value
		default:
			return f, usagef("unknown flag %q", a)
		}
	}
	return f, nil
}

// Run runs one `zdx-go service` invocation against h.
func Run(h *service.Host, args []string, stdout, stderr io.Writer) int {
	root := "."
	for len(args) > 0 && strings.HasPrefix(args[0], "--root") {
		name, value, hasValue := strings.Cut(args[0], "=")
		if name != "--root" {
			break
		}
		if !hasValue {
			if len(args) < 2 {
				fmt.Fprintln(stderr, "zdx-go service: --root needs a value")
				return 2
			}
			value, args = args[1], args[1:]
		}
		root, args = value, args[1:]
	}
	if wantsHelp(args) {
		fmt.Fprintln(stdout, usage)
		return 0
	}
	if len(args) == 0 {
		fmt.Fprintln(stderr, "zdx-go service: missing command (install, uninstall, start, stop, restart, restart-peers, run-queued-restart, status, logs)")
		return 2
	}
	a := &app{h: h, root: root, stdout: stdout}
	commands := map[string]func([]string) error{
		"install": a.install, "uninstall": a.uninstall, "start": a.start, "stop": a.stop,
		"restart": a.restart, "restart-peers": a.restartPeers, "run-queued-restart": a.runQueued,
		"status": a.status, "logs": a.logs, "generations": a.generations,
	}
	cmd, ok := commands[args[0]]
	if !ok {
		fmt.Fprintf(stderr, "zdx-go service: unknown command %q\n", args[0])
		return 2
	}
	var err error
	if len(args) > 1 && args[1] == "eval" && (args[0] == "start" || args[0] == "stop" || args[0] == "status") {
		err = a.eval(args[0], args[2:])
	} else {
		err = cmd(args[1:])
	}
	var usage usageError
	switch {
	case err == nil:
		return 0
	case errors.As(err, &usage):
		fmt.Fprintln(stderr, "zdx-go service:", err)
		return 2
	}
	fmt.Fprintln(stderr, err)
	return 1
}

type app struct {
	h      *service.Host
	root   string
	stdout io.Writer
}

func (a *app) println(s string) { fmt.Fprintln(a.stdout, s) }

func (a *app) eval(action string, args []string) error {
	bools := []string{"json"}
	var values []string
	switch action {
	case "start":
		bools, values = append(bools, "no-open"), []string{"port"}
	case "status":
		bools = append(bools, "observe")
	}
	f, err := parse(args, bools, values, false)
	if err != nil {
		return err
	}
	ctx := context.Background()
	var state service.EvalState
	if action == "start" {
		var port uint64
		if raw, ok := f.values["port"]; ok {
			port, err = strconv.ParseUint(raw, 10, 16)
			if err != nil {
				return usagef("--port needs a number from 0 to 65535")
			}
		}
		binary := os.Getenv("ZDX_BIN")
		if binary == "" {
			binary = a.h.DefaultProgram()
		}
		state, err = a.h.StartEval(ctx, binary, uint16(port), f.bools["no-open"])
	} else {
		state, err = a.h.EvalStatus(ctx)
		if action == "stop" && err == nil && state.Status == "running" {
			state, err = a.h.StopEval(ctx, state)
		}
	}
	if f.bools["json"] {
		if e := a.printJSON(state); e != nil {
			return e
		}
	} else if err == nil {
		a.println(state.Message())
	}
	return err
}

func (a *app) printJSON(v any) error {
	b, err := jsonLine(v)
	if err != nil {
		return err
	}
	a.println(string(b))
	return nil
}

func (a *app) install(args []string) error {
	f, err := parse(args, []string{"force"}, []string{"program", "generations"}, true)
	if err != nil {
		return err
	}
	services, err := service.ParseTarget(f.target)
	if err != nil {
		return err
	}
	program, hasProgram := f.values["program"]
	if hasProgram && len(services) > 1 {
		return fmt.Errorf("--program sets one service's program; install `%s` without it, or name one service", f.target)
	}
	generations, hasGenerations := f.values["generations"]
	if (hasGenerations || f.bools["force"]) && f.target != "engine" {
		return usagef("--generations and --force apply to `install engine` only")
	}
	programs := make([]string, len(services))
	for i, s := range services {
		programs[i] = a.h.DefaultProgramFor(s)
		if hasProgram {
			programs[i] = program
		}
	}
	// Every program is checked before any service is installed.
	for i, s := range services {
		if err := service.CheckProgram(s, programs[i]); err != nil {
			return err
		}
	}
	for i, s := range services {
		var msg string
		var err error
		if s == service.Engine {
			msg, err = a.installEngine(programs[i], generations, f.bools["force"])
		} else {
			msg, err = a.h.Install(s, programs[i], a.root)
		}
		var blocked *service.Blocked
		if errors.As(err, &blocked) {
			return fmt.Errorf("%w; wait for it to finish, or retry with `--force` to drop it", err)
		}
		if err != nil {
			return err
		}
		a.println(msg)
	}
	a.println("Logs: " + a.h.LogPath(service.Bot, true))
	return nil
}

// installEngine installs the engine on the install root generations: the
// installed engine's own, else the default.
func (a *app) installEngine(program, generations string, force bool) (string, error) {
	if generations == "" {
		if l, err := a.h.InstalledLaunch(service.Engine); err == nil && l != nil && l.Generations != "" {
			generations = l.Generations
		} else {
			generations = a.h.DefaultGenerations()
		}
	}
	return a.h.InstallEngine(program, a.root, generations, force)
}

func (a *app) generations(args []string) error {
	root := a.h.DefaultGenerations()
	if len(args) > 0 && strings.HasPrefix(args[0], "--generations") {
		name, value, hasValue := strings.Cut(args[0], "=")
		if name != "--generations" {
			return usagef("unknown flag %q", args[0])
		}
		if !hasValue {
			if len(args) < 2 {
				return usagef("--generations needs a value")
			}
			value, args = args[1], args[1:]
		}
		root, args = value, args[1:]
	}
	if !filepath.IsAbs(root) {
		return usagef("--generations must be an absolute path, not %q", root)
	}
	if len(args) == 0 {
		return usagef("generations: missing command (stage, use, list, check, prune)")
	}
	one := func(rest []string) (string, error) {
		if len(rest) != 1 || strings.HasPrefix(rest[0], "--") {
			return "", usagef("generations %s takes one generation id", args[0])
		}
		return rest[0], nil
	}
	switch args[0] {
	case "stage":
		f, err := parse(args[1:], nil, []string{"id", "zdx", "zdx-go", "sign"}, false)
		if err != nil {
			return err
		}
		g, err := a.h.Stage(service.StageOptions{Generations: root, ID: f.values["id"], Zdx: f.values["zdx"], ZdxGo: f.values["zdx-go"], Sign: f.values["sign"]})
		if err != nil {
			return err
		}
		a.println(fmt.Sprintf("Staged generation %s (%s); `current` is unchanged", g.ID, g.Path))
		return nil
	case "use":
		id, err := one(args[1:])
		if err != nil {
			return err
		}
		previous, err := a.h.Use(root, id)
		if err != nil {
			return err
		}
		if previous == "" {
			previous = "none"
		}
		a.println(fmt.Sprintf("current: %s (was %s); a running engine keeps its generation until `zdx service restart engine`", id, previous))
		return nil
	case "check":
		g, err := a.h.CheckGeneration(root)
		if err != nil {
			return err
		}
		a.println(fmt.Sprintf("current generation %s passes the coordinator check", g.ID))
		return nil
	case "prune":
		id, err := one(args[1:])
		if err != nil {
			return err
		}
		if err := a.h.Prune(root, id); err != nil {
			return err
		}
		a.println("Pruned generation " + id)
		return nil
	case "list":
		f, err := parse(args[1:], []string{"json"}, nil, false)
		if err != nil {
			return err
		}
		gens, err := a.h.Generations(root)
		if err != nil {
			return err
		}
		if f.bools["json"] {
			return a.printJSON(struct {
				Generations []service.Generation `json:"generations"`
				Root        string               `json:"root"`
			}{gens, root})
		}
		if len(gens) == 0 {
			a.println("No generations under " + root)
		}
		for _, g := range gens {
			mark := " "
			if g.Current {
				mark = "*"
			}
			line := fmt.Sprintf("%s %s", mark, g.ID)
			if len(g.InUse) > 0 {
				line += fmt.Sprintf("  in use by PID %v", g.InUse)
			}
			a.println(line)
		}
		return nil
	}
	return usagef("generations: unknown command %q", args[0])
}

func (a *app) eachTarget(args []string, bools []string, do func(service.Service, flags) (string, error)) error {
	f, err := parse(args, bools, nil, true)
	if err != nil {
		return err
	}
	services, err := service.ParseTarget(f.target)
	if err != nil {
		return err
	}
	for _, s := range services {
		msg, err := do(s, f)
		if err != nil {
			return err
		}
		a.println(msg)
	}
	return nil
}

func (a *app) uninstall(args []string) error {
	return a.eachTarget(args, nil, func(s service.Service, _ flags) (string, error) { return a.h.Uninstall(s) })
}

func (a *app) start(args []string) error {
	return a.eachTarget(args, nil, func(s service.Service, _ flags) (string, error) { return a.h.Start(s) })
}

func (a *app) stop(args []string) error {
	return a.eachTarget(args, []string{"force"}, func(s service.Service, f flags) (string, error) {
		msg, err := a.h.Stop(s, f.bools["force"])
		var blocked *service.Blocked
		if errors.As(err, &blocked) {
			return "", fmt.Errorf("%w; wait for it to finish, or retry with `--force` to drop it", err)
		}
		return msg, err
	})
}

func (a *app) restart(args []string) error {
	f, err := parse(args, []string{"force", "queue", "json"}, []string{"thread"}, true)
	if err != nil {
		return err
	}
	_, hasThread := f.values["thread"]
	switch {
	case f.bools["force"] && f.bools["queue"]:
		return usagef("--force cannot be used with --queue")
	case !f.bools["queue"] && (hasThread || f.bools["json"]):
		return usagef("--thread and --json need --queue")
	}
	services, err := service.ParseTarget(f.target)
	if err != nil {
		return err
	}
	if f.bools["queue"] {
		return a.queue(services, f)
	}
	lines, err := a.h.Restart(services, f.bools["force"])
	var blocked *service.Blocked
	if errors.As(err, &blocked) {
		return fmt.Errorf("%w; queue it with `--queue`, wait for active work to finish, or retry with `--force` to interrupt it", err)
	}
	if err != nil {
		return err
	}
	for _, l := range lines {
		a.println(l)
	}
	return nil
}

// queue hands the restart to the bot, which performs it once no agent run
// is active. The thread to announce in is --thread, else ZDX_THREAD_ID.
func (a *app) queue(services []service.Service, f flags) error {
	thread, ok := f.values["thread"]
	if !ok {
		thread, ok = os.LookupEnv("ZDX_THREAD_ID")
	}
	var threadID *string
	if ok && strings.TrimSpace(thread) != "" {
		threadID = &thread
	}
	out, err := a.h.Queue(services, threadID)
	if err != nil {
		return err
	}
	active := len(a.h.ActiveRuns())
	if f.bools["json"] {
		return a.printJSON(queueJSON(out, active))
	}
	names := make([]string, len(out.Request.Services))
	for i, s := range out.Request.Services {
		names[i] = string(s)
	}
	if out.AlreadyPending {
		a.println("A restart was already queued; it now covers " + strings.Join(names, ", ") + ".")
	} else {
		a.println("Restart queued for " + strings.Join(names, ", ") + ".")
	}
	a.println("The bot performs it as soon as no agent run is active (" + strconv.Itoa(active) + " active now). Check with `zdx service status`.")
	return nil
}

func (a *app) restartPeers(args []string) error {
	f, err := parse(args, []string{"force", "json"}, nil, false)
	if err != nil {
		return err
	}
	lines, err := a.h.RestartPeers(f.bools["force"])
	var blocked *service.Blocked
	switch {
	case err == nil && f.bools["json"]:
		return a.printJSON(peersJSON{Outcome: "restarted", Text: strings.Join(lines, ", ")})
	case err == nil:
		for _, l := range lines {
			a.println(l)
		}
		return nil
	case f.bools["json"] && errors.As(err, &blocked):
		return a.printJSON(peersJSON{Outcome: "blocked", Text: err.Error()})
	}
	return err
}

func (a *app) runQueued(args []string) error {
	f, err := parse(args, []string{"json"}, nil, false)
	if err != nil {
		return err
	}
	run := a.h.RunQueued()
	if f.bools["json"] {
		return a.printJSON(run)
	}
	if run.Message != nil {
		a.println(*run.Message)
	} else {
		a.println(run.Status)
	}
	return nil
}

func (a *app) status(args []string) error {
	f, err := parse(args, []string{"json", "observe"}, nil, false)
	if err != nil {
		return err
	}
	a.h.Observe = f.bools["observe"]
	return a.h.WriteStatus(a.stdout, f.bools["json"])
}

func (a *app) logs(args []string) error {
	f, err := parse(args, []string{"err"}, []string{"lines"}, true)
	if err != nil {
		return err
	}
	lines := 40
	if v, ok := f.values["lines"]; ok {
		n, err := strconv.ParseUint(v, 10, 64)
		if err != nil {
			return usagef("invalid --lines %q", v)
		}
		lines = int(min(n, math.MaxInt32))
	}
	services, err := service.ParseTarget(f.target)
	if err != nil {
		return err
	}
	return a.h.WriteLogs(a.stdout, services, lines, f.bools["err"])
}

func jsonLine(v any) ([]byte, error) { return service.EncodeJSON(v, false) }

type peersJSON struct {
	Outcome string `json:"outcome"`
	Text    string `json:"text"`
}

// queueJSON is `restart --queue --json`; keys sorted, as the Rust CLI
// printed them.
func queueJSON(out service.QueueOutcome, active int) any {
	return struct {
		ActiveRuns     int  `json:"active_runs"`
		AlreadyPending bool `json:"already_pending"`
		Request        any  `json:"request"`
	}{active, out.AlreadyPending, out.Request.Sorted()}
}
