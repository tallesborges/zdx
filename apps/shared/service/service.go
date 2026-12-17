// Package service owns the launchd lifecycle of the long-lived ZDX
// services: `bot` (the Go gateway), `scheduler` (`zdx jobs scheduler`), and
// `engine` (the Go coordinator, `zdx engine launch`). It is the one implementation of `zdx
// service` (docs/SPEC.md `zdx service ...`): status, logs, install and
// uninstall with plist rendering, start, stop, restart with the guard that
// refuses to drop work, and the queued restart the bot performs.
//
// launchd owns process lifetime (start at login, restart on crash, restart
// after the bot's `/restart`); this package owns the ergonomics. Whether a
// service runs comes from its PID file (`$ZDX_HOME/run/<name>.pid`), which
// each service writes itself. Liveness never trusts `kill(pid, 0)` alone: a
// zombie passes it (see Alive).
//
// Eval is separate: an on-demand process controlled over its own Unix
// socket. It is never installed, supervised, or included in All.
//
// The Rust side keeps read-only views of the same launchd files
// (`zdx_engine::service::state`, `installed_launch`): the formats here are
// shared with it and must not change without it.
package service

import (
	"fmt"
	"io"
	"os"
	"path/filepath"
	"time"
)

// SupervisorEnv is set in every plist so a launchd-started service knows it
// is supervised (the bot's `/restart` gate).
const SupervisorEnv = "ZDX_SERVICE_SUPERVISOR"

// Service is one managed service.
type Service string

const (
	Bot       Service = "bot"
	Scheduler Service = "scheduler"
	Engine    Service = "engine"
)

// All is every managed service, in display order.
var All = []Service{Bot, Scheduler, Engine}

// Label is the launchd label, `dev.zdx.<name>`.
func (s Service) Label() string { return "dev.zdx." + string(s) }

// ParseTarget resolves `bot`, `scheduler`, `engine`, or `all`.
func ParseTarget(target string) ([]Service, error) {
	switch target {
	case "all":
		return append([]Service(nil), All...), nil
	case "bot", "scheduler", "engine":
		return []Service{Service(target)}, nil
	}
	return nil, fmt.Errorf("unknown service '%s' (expected: bot, scheduler, engine, all)", target)
}

// Timing holds the waits of the lifecycle steps; tests shorten them.
type Timing struct {
	// Poll and Polls bound the waits for a booted-out job to leave the
	// domain and for a restarted service's new PID.
	Poll  time.Duration
	Polls int
	// EngineReady bounds the wait for a restarted engine to answer.
	EngineReady time.Duration
	// Preflight bounds the bot program's preflight.
	Preflight time.Duration
}

// DefaultTiming is what `zdx service` uses.
var DefaultTiming = Timing{Poll: 250 * time.Millisecond, Polls: 40, EngineReady: 30 * time.Second, Preflight: 30 * time.Second}

// Host is everything the lifecycle reads from the machine.
type Host struct {
	// Home is the user's home directory: `~/Library/LaunchAgents` and
	// `~/.local/bin` are under it.
	Home string
	// ZdxHome is the ZDX home: PID files, markers, logs, the restart queue.
	ZdxHome string
	// UID names the launchd GUI domain, `gui/<uid>`.
	UID int
	// Launchd runs launchctl.
	Launchd Launchd
	// Observe changes nothing while reading: a stale PID file or run marker
	// is reported as gone and left in place (`status --observe`).
	Observe bool
	Timing  Timing
	// Now is the clock (time.Now when nil).
	Now func() time.Time
	// Warn receives warnings (the bot preflight's).
	Warn io.Writer
}

// FromEnv is the Host of this process: HOME, ZDX_HOME (default
// `$HOME/.zdx`), this user, and launchctl from PATH.
func FromEnv() Host {
	home := os.Getenv("HOME")
	if home == "" {
		home = os.Getenv("USERPROFILE")
	}
	if home == "" {
		home = "."
	}
	// Set but empty is a (relative) home, as in Rust; only unset defaults.
	zdxHome, ok := os.LookupEnv("ZDX_HOME")
	if !ok {
		zdxHome = filepath.Join(home, ".zdx")
	}
	return Host{Home: home, ZdxHome: zdxHome, UID: os.Getuid(), Launchd: Launchctl{Program: "launchctl"},
		Timing: DefaultTiming, Warn: os.Stderr}
}

func (h *Host) now() time.Time {
	if h.Now != nil {
		return h.Now()
	}
	return time.Now()
}

// PlistPath is `~/Library/LaunchAgents/<label>.plist`.
func (h *Host) PlistPath(s Service) string {
	return filepath.Join(h.Home, "Library", "LaunchAgents", s.Label()+".plist")
}

// LogPath is the captured stdout (`err` false) or stderr of s.
func (h *Host) LogPath(s Service, err bool) string {
	ext := "out"
	if err {
		ext = "err"
	}
	return filepath.Join(h.logsDir(), string(s)+"."+ext)
}

func (h *Host) logsDir() string         { return filepath.Join(h.ZdxHome, "run", "logs") }
func (h *Host) runPath(n string) string { return filepath.Join(h.ZdxHome, "run", n) }

// DefaultProgram is the installed `zdx`, `~/.local/bin/zdx`: never the
// calling binary, so a restart picks up the freshly installed build.
func (h *Host) DefaultProgram() string { return filepath.Join(h.Home, ".local", "bin", "zdx") }

// DefaultGoProgram is the installed `zdx-go`.
func (h *Host) DefaultGoProgram() string { return filepath.Join(h.Home, ".local", "bin", "zdx-go") }

// DefaultProgramFor is what s runs without `--program`: `zdx-go` for the
// bot (as `zdx-go gateway`), the installed `zdx` otherwise.
func (h *Host) DefaultProgramFor(s Service) string {
	if s == Bot {
		return h.DefaultGoProgram()
	}
	return h.DefaultProgram()
}

func (h *Host) domainTarget() string           { return fmt.Sprintf("gui/%d", h.UID) }
func (h *Host) serviceTarget(s Service) string { return h.domainTarget() + "/" + s.Label() }

// agentPath is the PATH of every service: launchd agents inherit a minimal
// one, so spawned helpers (`cargo`, `ffmpeg`, `git`) would not be found.
func (h *Host) agentPath() string {
	home := h.Home
	return home + "/.cargo/bin:" + home + "/.bun/bin:" + home + "/.local/bin:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin"
}

func isFile(path string) bool {
	info, err := os.Stat(path)
	return err == nil && info.Mode().IsRegular()
}

// Installed reports whether s has a plist.
func (h *Host) Installed(s Service) bool { return isFile(h.PlistPath(s)) }

func (h *Host) requireInstalled(s Service) error {
	if h.Installed(s) {
		return nil
	}
	return fmt.Errorf("%s is not installed — run `zdx service install %s` first", s, s)
}

// FormatUptime is the short uptime the CLI and the monitor show.
func FormatUptime(d time.Duration) string {
	secs := uint64(d / time.Second)
	switch {
	case secs < 60:
		return fmt.Sprintf("%ds", secs)
	case secs < 3600:
		return fmt.Sprintf("%dm", secs/60)
	case secs < 86400:
		return fmt.Sprintf("%dh %dm", secs/3600, (secs%3600)/60)
	}
	return fmt.Sprintf("%dd %dh", secs/86400, (secs%86400)/3600)
}
