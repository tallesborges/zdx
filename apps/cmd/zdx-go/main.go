// Command zdx-go is the Go half of zdx: one binary with a command per Go
// program. Rust `zdx` stays the command people type and execs this binary
// with the command first (crates/zdx-cli/src/cli/commands/go_program.rs);
// the bot service runs `zdx-go gateway --root ROOT bot` directly.
//
// Usage: zdx-go <command> ARGS
//
//	gateway  the Telegram bot and Mini App server (`zdx bot`, the bot service)
//	monitor  the read-only dashboard (`zdx monitor`)
//	tui      the interactive chat (bare `zdx` on a terminal)
//	quota    live subscription quotas (`zdx quota`)
//	jobs     the jobs program (`zdx jobs`, and the scheduler service)
//	git      the Git views as JSON (`zdx git`)
//	service  the launchd lifecycle of the services (`zdx service`)
//	acp      the Agent Client Protocol agent for editors (`zdx acp`)
//	media    local image work Rust asks for (JSON on stdin; run by zdx)
//	telegram outbound Telegram sends Rust asks for (JSON on stdin; run by zdx)
//	auth     provider login and logout (`zdx login`, `zdx logout`), and the
//	         token refresh Rust asks for (JSON on stdin; run by zdx)
//	coordinator  pilot: one turn through a pinned Rust runner (not run by zdx)
//	secret   fill a browser field with a value the user types in the Mini App (`zdx secret`)
//	version  print the zdx version this binary was built with
package main

import (
	"fmt"
	"io"
	"os"

	acp "github.com/tallesborges/zdx/apps/acp/cli"
	coordinator "github.com/tallesborges/zdx/apps/coordinator/cli"
	gateway "github.com/tallesborges/zdx/apps/gateway/cli"
	monitor "github.com/tallesborges/zdx/apps/monitor/cli"
	git "github.com/tallesborges/zdx/apps/shared/gitview/cli"
	jobs "github.com/tallesborges/zdx/apps/shared/jobs/cli"
	media "github.com/tallesborges/zdx/apps/shared/media/cli"
	auth "github.com/tallesborges/zdx/apps/shared/oauth/cli"
	quota "github.com/tallesborges/zdx/apps/shared/quota/cli"
	secret "github.com/tallesborges/zdx/apps/shared/secret/cli"
	service "github.com/tallesborges/zdx/apps/shared/service/cli"
	telegram "github.com/tallesborges/zdx/apps/shared/telegram/cli"
	"github.com/tallesborges/zdx/apps/shared/version"
	tui "github.com/tallesborges/zdx/apps/tui/cli"
)

const usage = `usage: zdx-go <command> ARGS

  gateway  the Telegram bot and Mini App server (zdx bot, the bot service)
  monitor  the read-only dashboard (zdx monitor)
  tui      the interactive chat (bare zdx on a terminal)
  quota    live subscription quotas (zdx quota)
  jobs     the jobs program (zdx jobs, and the scheduler service)
  git      the Git views as JSON (zdx git)
  service  the launchd lifecycle of the services (zdx service)
  acp      the Agent Client Protocol agent for editors (zdx acp)
  media    local image work Rust asks for (JSON on stdin; run by zdx)
  telegram outbound Telegram sends Rust asks for (JSON on stdin; run by zdx)
  auth     provider login and logout (zdx login, zdx logout), and the
           token refresh Rust asks for (JSON on stdin; run by zdx)
  coordinator  pilot: one turn through a pinned Rust runner (not run by zdx)
  secret   fill a browser field with a value the user types in the Mini App (zdx secret)
  version  print the zdx version this binary was built with

Run these through zdx; it passes --root, ZDX_HOME, and ZDX_BIN.`

var commands = map[string]func([]string) int{
	"gateway":     gateway.Main,
	"monitor":     monitor.Main,
	"tui":         tui.Main,
	"quota":       quota.Main,
	"jobs":        jobs.Main,
	"git":         git.Main,
	"service":     service.Main,
	"acp":         acp.Main,
	"media":       media.Main,
	"telegram":    telegram.Main,
	"auth":        auth.Main,
	"coordinator": coordinator.Main,
	"secret":      secret.Main,
}

func main() {
	os.Exit(run(os.Args[1:], os.Stdout, os.Stderr))
}

func run(args []string, stdout, stderr io.Writer) int {
	if len(args) == 0 {
		fmt.Fprintln(stderr, usage)
		return 2
	}
	switch args[0] {
	case "-h", "--help", "help":
		fmt.Fprintln(stdout, usage)
		return 0
	case "version", "--version":
		if version.Zdx == "" {
			fmt.Fprintln(stderr, "zdx-go: built without a zdx version (build with apps/shared/ldflags.sh)")
			return 1
		}
		fmt.Fprintln(stdout, "zdx-go", version.Zdx)
		return 0
	}
	command, ok := commands[args[0]]
	if !ok {
		fmt.Fprintf(stderr, "zdx-go: unknown command %q\n%s\n", args[0], usage)
		return 2
	}
	return command(args[1:])
}
