package service

import (
	"bufio"
	"context"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net"
	"os"
	"os/exec"
	"path/filepath"
	"strconv"
	"syscall"
	"time"
)

// EvalState is independent of launchd. The instance is only for binding a
// confirmation to the server that was observed, never for browser access.
type EvalState struct {
	Service    string `json:"service"`
	Status     string `json:"status"`
	PID        int    `json:"pid,omitempty"`
	UptimeSecs uint64 `json:"uptime_secs"`
	Busy       bool   `json:"busy"`
	Browser    string `json:"browser,omitempty"`
	instance   string
}

func (s EvalState) Action() string {
	switch {
	case s.Status == "stopped":
		return "start"
	case s.Status == "running" && !s.Busy:
		return "stop"
	}
	return ""
}

func (s EvalState) SameInstance(other EvalState) bool {
	return s.Status == other.Status && s.instance == other.instance && s.PID == other.PID
}

func (s EvalState) Message() string {
	switch {
	case s.Status == "stopped":
		return "Eval stopped"
	case s.Status != "running":
		return "Cannot verify Eval. Check the private store or retry."
	case s.Busy:
		return "Eval is busy. Wait for active work to finish before stopping."
	case s.Browser == "manual" || s.Browser == "failed":
		return "Eval running. Open ~/.zdx-eval/open.html in a browser."
	default:
		return fmt.Sprintf("Eval running (pid %d)", s.PID)
	}
}

var (
	errEvalUnknown = errors.New("cannot verify Eval; check the private store or retry")
	errEvalChanged = errors.New("Eval changed since confirmation; refresh and try again")
	errEvalBusy    = errors.New("Eval is busy; wait for active work to finish")
)

func (h *Host) EvalStatus(ctx context.Context) (EvalState, error) {
	return h.evalControl(ctx, "")
}

// Only the server can stop itself. Never signal a PID or remove another
// instance's socket. A stale socket without the store lock is stopped.
func (h *Host) evalControl(ctx context.Context, stop string) (EvalState, error) {
	unknown := EvalState{Service: "eval", Status: "unknown"}
	stopped := EvalState{Service: "eval", Status: "stopped"}
	if !filepath.IsAbs(h.Home) {
		return unknown, errEvalUnknown
	}
	dir := filepath.Join(h.Home, ".zdx-eval")
	fd, err := syscall.Open(dir, syscall.O_DIRECTORY|syscall.O_NOFOLLOW|syscall.O_CLOEXEC, 0)
	if errors.Is(err, syscall.ENOENT) {
		return stopped, nil
	}
	if err != nil {
		return unknown, errEvalUnknown
	}
	defer syscall.Close(fd)
	var st syscall.Stat_t
	if syscall.Fstat(fd, &st) != nil || int(st.Uid) != os.Geteuid() || st.Mode&0o777 != 0o700 {
		return unknown, errEvalUnknown
	}
	if err := syscall.Flock(fd, syscall.LOCK_SH|syscall.LOCK_NB); err == nil {
		_ = syscall.Flock(fd, syscall.LOCK_UN)
		return stopped, nil
	} else if !errors.Is(err, syscall.EWOULDBLOCK) {
		return unknown, errEvalUnknown
	}
	path := filepath.Join(dir, "ctl")
	info, err := os.Lstat(path)
	if err != nil || info.Mode()&os.ModeSocket == 0 {
		return unknown, errEvalUnknown
	}
	ctx, cancel := context.WithTimeout(ctx, time.Second)
	defer cancel()
	conn, err := (&net.Dialer{}).DialContext(ctx, "unix", path)
	if err != nil {
		return unknown, errEvalUnknown
	}
	defer conn.Close()
	deadline, _ := ctx.Deadline()
	if conn.SetDeadline(deadline) != nil {
		return unknown, errEvalUnknown
	}
	r := bufio.NewReader(io.LimitReader(conn, 1024))
	line, err := r.ReadBytes('\n')
	var hello struct {
		Protocol int    `json:"protocol"`
		Instance string `json:"instance"`
		PID      int    `json:"pid"`
		Uptime   uint64 `json:"uptime_secs"`
		Busy     *bool  `json:"busy"`
		Browser  string `json:"browser"`
	}
	if err != nil || json.Unmarshal(line, &hello) != nil || hello.Protocol != 1 || hello.PID <= 0 || hello.Busy == nil || len(hello.Instance) != 32 {
		return unknown, errEvalUnknown
	}
	if _, err = hex.DecodeString(hello.Instance); err != nil {
		return unknown, errEvalUnknown
	}
	switch hello.Browser {
	case "manual", "opening", "opened", "failed", "authenticated":
	default:
		return unknown, errEvalUnknown
	}
	state := EvalState{Service: "eval", Status: "running", PID: hello.PID, UptimeSecs: hello.Uptime,
		Busy: *hello.Busy, Browser: hello.Browser, instance: hello.Instance}
	if stop == "" {
		return state, nil
	}
	if stop != state.instance {
		return state, errEvalChanged
	}
	if state.Busy {
		return state, errEvalBusy
	}
	if _, err = fmt.Fprintln(conn, "stop", stop); err != nil {
		return unknown, errEvalUnknown
	}
	switch reply, _ := r.ReadString('\n'); reply {
	case "busy\n":
		state.Busy = true
		return state, errEvalBusy
	case "stopping\n":
		state.Status = "stopping"
		return state, nil
	default:
		return unknown, errEvalUnknown
	}
}

// StopEval refuses a replacement instance, even if the OS reused its PID.
func (h *Host) StopEval(ctx context.Context, seen EvalState) (EvalState, error) {
	if seen.Status != "running" || seen.instance == "" {
		return seen, errEvalChanged
	}
	state, err := h.evalControl(ctx, seen.instance)
	if err != nil || state.Status == "stopped" {
		return state, err
	}
	ctx, cancel := context.WithTimeout(ctx, 5*time.Second)
	defer cancel()
	for {
		select {
		case <-ctx.Done():
			return state, errors.New("Eval stop not confirmed; check status again")
		case <-time.After(50 * time.Millisecond):
			current, err := h.EvalStatus(ctx)
			if err == nil && current.Status == "stopped" {
				return current, nil
			}
			if err == nil && current.instance != seen.instance {
				return current, errEvalChanged
			}
		}
	}
}

// StartEval detaches the normal foreground command from its caller. Its
// existing store lock arbitrates concurrent starts, including foreground ones.
func (h *Host) StartEval(ctx context.Context, binary string, port uint16, noOpen bool) (EvalState, error) {
	state, err := h.EvalStatus(ctx)
	if err != nil || state.Status == "running" {
		return state, err
	}
	// Never detach a process the caller cannot reach to stop it.
	if len(filepath.Join(h.Home, ".zdx-eval", "ctl")) >= len(syscall.RawSockaddrUnix{}.Path) {
		return state, errors.New("Eval socket path is too long; run zdx eval in the foreground")
	}
	if _, err := exec.LookPath("bun"); err != nil {
		return state, errors.New("Eval needs Bun on PATH")
	}
	if !filepath.IsAbs(binary) {
		return state, errors.New("Eval needs an absolute zdx executable path")
	}
	args := []string{"eval", "--port", strconv.Itoa(int(port))}
	if noOpen {
		args = append(args, "--no-open")
	}
	cmd := exec.Command(binary, args...)
	cmd.SysProcAttr = &syscall.SysProcAttr{Setsid: true}
	cmd.Dir = h.Home
	cmd.Env = append(os.Environ(), "HOME="+h.Home, "ZDX_HOME="+h.ZdxHome)
	if err := ctx.Err(); err != nil {
		return state, err
	}
	if err := cmd.Start(); err != nil {
		return state, errors.New("could not start zdx eval; check the zdx executable")
	}
	done := make(chan struct{})
	go func() { _ = cmd.Wait(); close(done) }()
	ctx, cancel := context.WithTimeout(ctx, 10*time.Second)
	defer cancel()
	for {
		select {
		case <-ctx.Done():
			return EvalState{Service: "eval", Status: "unknown"}, errors.New("Eval start not confirmed; check status again")
		case <-done:
			current, err := h.EvalStatus(ctx)
			if err == nil && current.Status == "running" {
				return current, nil
			}
			return current, errors.New("Eval exited during startup; check the port and store with zdx eval --no-open")
		case <-time.After(75 * time.Millisecond):
			current, err := h.EvalStatus(ctx)
			if err == nil && current.Status == "running" && (current.Browser != "opening" || current.UptimeSecs >= 2) {
				return current, nil
			}
		}
	}
}
