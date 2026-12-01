package secret

import (
	"encoding/json"
	"fmt"
	"os"
	"path/filepath"
	"regexp"
	"strconv"
	"time"
)

// Leases tell the Playwright wrapper (the playwright skill's
// playwright_cli.sh) that a secret may be in a page: while a live lease
// exists it refuses the commands that read page content (snapshot,
// screenshot, eval, ...). A tainted session had a secret filled: the
// wrapper refuses its network inspection (a login request body holds the
// value) until the session closes. Both are a guard for an agent that
// follows the rules, not a boundary: the agent's shell can reach the
// browser in other ways.

// LeaseDir is where leases live under a ZDX home.
func LeaseDir(home string) string { return filepath.Join(home, "run", "secret-leases") }

type lease struct {
	PID     int    `json:"pid"`
	Session string `json:"session"`
	Until   int64  `json:"until"`
}

// takeLease writes this process's lease; release removes it.
func takeLease(home, session string, until time.Time) (release func(), err error) {
	dir := LeaseDir(home)
	if err := os.MkdirAll(dir, 0o700); err != nil {
		return nil, err
	}
	path := filepath.Join(dir, "active-"+strconv.Itoa(os.Getpid())+".json")
	data, _ := json.Marshal(lease{PID: os.Getpid(), Session: session, Until: until.Unix()})
	if err := os.WriteFile(path, data, 0o600); err != nil {
		return nil, err
	}
	return func() { _ = os.Remove(path) }, nil
}

var unsafeSession = regexp.MustCompile(`[^A-Za-z0-9._-]`)

// taintPath is the marker of a session that had a secret filled.
func taintPath(home, session string) string {
	if session == "" {
		session = "default"
	}
	return filepath.Join(LeaseDir(home), "tainted-"+unsafeSession.ReplaceAllString(session, "_"))
}

func taint(home, session string) error {
	if err := os.MkdirAll(LeaseDir(home), 0o700); err != nil {
		return err
	}
	return os.WriteFile(taintPath(home, session), []byte(fmt.Sprintln(time.Now().Unix())), 0o600)
}
