// Package cli is `zdx-go secret`, which `zdx secret` runs in its own place.
//
// Usage: zdx-go secret [--root ROOT] fill --cdp URL [--session NAME]
// --field TARGET=ask:KIND [--field ...] --submit TARGET [--note TEXT]
// [--timeout 5m] [--settle 15s] [--thread ID]
//
// It asks the user for the values in the Telegram Mini App, types them into
// the page through its own DevTools connection, presses the submit button,
// clears what is left, and prints a JSON result without the values.
package cli

import (
	"context"
	"encoding/json"
	"errors"
	"flag"
	"fmt"
	"io"
	"os"
	"os/exec"
	"os/signal"
	"path/filepath"
	"strings"
	"syscall"
	"time"

	"github.com/tallesborges/zdx/apps/shared/secret"
)

const usage = `usage: zdx secret fill --cdp URL [--session NAME] --field TARGET=ask:KIND [--field ...] --submit TARGET [options]

Ask the user for one-time values (a password, a code, card data) in the
Telegram Mini App and type them into browser fields. The values never reach
the agent, the thread, Telegram chat, or disk. The result is JSON without
the values.

  --cdp URL          the browser's DevTools endpoint, http://127.0.0.1:PORT
  --session NAME     the playwright-cli session whose snapshot refs you use
  --field T=ask:K    a field to fill: T is a snapshot ref (e12) or
                     css=SELECTOR; K is password, otp, card-number,
                     card-cvv, card-expiry, or pin (repeat, up to 8)
  --submit T         the button to press after the fill (required)
  --note TEXT        why you need it, shown to the user as unverified
  --timeout D        how long the user has (default 5m, 30s to 15m)
  --settle D         wait after the submit before leftover fields are
                     cleared (default 15s)
  --thread ID        the thread to ask in (default $ZDX_THREAD_ID)

The playwright-cli command is $ZDX_PLAYWRIGHT_CLI, else playwright-cli on
PATH, else npx --yes --package @playwright/cli playwright-cli.`

type fieldFlags []secret.Field

func (f *fieldFlags) String() string { return "" }

func (f *fieldFlags) Set(v string) error {
	field, err := secret.ParseField(v)
	if err != nil {
		return err
	}
	*f = append(*f, field)
	return nil
}

// Main runs `zdx-go secret ARGS` and returns the exit code.
func Main(args []string) int {
	ctx, stop := signal.NotifyContext(context.Background(), os.Interrupt, syscall.SIGTERM)
	defer stop()
	return run(ctx, args, os.Getenv, os.Stdout, os.Stderr)
}

func run(ctx context.Context, args []string, getenv func(string) string, stdout, stderr io.Writer) int {
	global := flag.NewFlagSet("zdx-go secret", flag.ContinueOnError)
	global.SetOutput(io.Discard)
	global.String("root", "", "project root (accepted from zdx; unused)")
	if err := global.Parse(args); errors.Is(err, flag.ErrHelp) {
		fmt.Fprintln(stdout, usage)
		return 0
	} else if err != nil {
		fmt.Fprintf(stderr, "zdx secret: %v\n%s\n", err, usage)
		return 2
	}
	rest := global.Args()
	if len(rest) == 0 || rest[0] == "help" {
		fmt.Fprintln(stdout, usage)
		return 0
	}
	if rest[0] != "fill" {
		fmt.Fprintf(stderr, "zdx secret: unknown command %q\n%s\n", rest[0], usage)
		return 2
	}
	fs := flag.NewFlagSet("zdx secret fill", flag.ContinueOnError)
	fs.SetOutput(io.Discard)
	var fields fieldFlags
	o := secret.Options{Progress: stderr}
	fs.StringVar(&o.CDP, "cdp", "", "")
	fs.StringVar(&o.Session, "session", "", "")
	fs.Var(&fields, "field", "")
	fs.StringVar(&o.Submit, "submit", "", "")
	fs.StringVar(&o.Note, "note", "", "")
	fs.DurationVar(&o.TTL, "timeout", 5*time.Minute, "")
	fs.DurationVar(&o.Settle, "settle", 15*time.Second, "")
	fs.StringVar(&o.ThreadID, "thread", getenv("ZDX_THREAD_ID"), "")
	if err := fs.Parse(rest[1:]); errors.Is(err, flag.ErrHelp) {
		fmt.Fprintln(stdout, usage)
		return 0
	} else if err != nil {
		return report(stdout, secret.Result{Error: secret.ErrUsage, Message: err.Error()})
	}
	if fs.NArg() > 0 {
		return report(stdout, secret.Result{Error: secret.ErrUsage, Message: fmt.Sprintf("unexpected argument %q", fs.Arg(0))})
	}
	o.Fields = fields
	o.Home = zdxHome(getenv)
	o.PlaywrightCLI = playwrightCLI(getenv)
	return report(stdout, secret.Fill(ctx, o))
}

func report(stdout io.Writer, res secret.Result) int {
	data, _ := json.MarshalIndent(res, "", "  ")
	fmt.Fprintln(stdout, string(data))
	if res.OK {
		return 0
	}
	if res.Error == secret.ErrUsage {
		return 2
	}
	return 1
}

func zdxHome(getenv func(string) string) string {
	if h := getenv("ZDX_HOME"); h != "" {
		return h
	}
	home, _ := os.UserHomeDir()
	return filepath.Join(home, ".zdx")
}

func playwrightCLI(getenv func(string) string) []string {
	if p := strings.TrimSpace(getenv("ZDX_PLAYWRIGHT_CLI")); p != "" {
		return []string{p}
	}
	if p, err := exec.LookPath("playwright-cli"); err == nil {
		return []string{p}
	}
	return []string{"npx", "--yes", "--package", "@playwright/cli", "playwright-cli"}
}
