//go:build unix

package cli

import (
	"context"
	"fmt"
	"io"
	"path/filepath"

	"github.com/tallesborges/zdx/apps/coordinator"
)

// serve runs `zdx-go coordinator serve`: the engine socket of the home for
// ordinary chat and zdit turns, until a signal.
func serve(ctx context.Context, zdxHome, root, runner string, stderr io.Writer) int {
	if runner == "" || !filepath.IsAbs(runner) {
		fmt.Fprintf(stderr, "zdx-go coordinator: serve needs an absolute runner: pass --runner or set $%s\n", RunnerEnv)
		return 2
	}
	if root == "" {
		root = "."
	}
	root, err := filepath.Abs(root)
	if err != nil {
		fmt.Fprintln(stderr, "zdx-go coordinator:", err)
		return 2
	}
	s := &coordinator.Server{Home: zdxHome, Runner: runner, Root: root}
	// Before the socket and the PID file: a runner that cannot serve
	// this coordinator takes over nothing and reconciles nothing.
	if err := s.Prepare(ctx); err != nil {
		fmt.Fprintln(stderr, "zdx-go coordinator:", err)
		return 1
	}
	ln, stop, err := s.Listen()
	if err != nil {
		fmt.Fprintln(stderr, "zdx-go coordinator:", err)
		return 1
	}
	defer stop()
	fmt.Fprintf(stderr, "zdx-go coordinator: serving %s (runner %s)\n", ln.Addr(), s.Runner)
	if err := s.Serve(ctx, ln); err != nil {
		fmt.Fprintln(stderr, "zdx-go coordinator:", err)
		return 1
	}
	return 0
}
