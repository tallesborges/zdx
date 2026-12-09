package service

import (
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"unicode"
	"unicode/utf8"
)

// botExitTimeoutSecs is launchd's wait after SIGTERM before SIGKILL when it
// stops the bot (`ExitTimeOut`): above the gateway's graceful drain (2 min,
// plus its update confirm and reply timeout). Other services keep launchd's
// default.
const botExitTimeoutSecs = 150

// cliArgs are the arguments after the program path. generations is the
// engine's install root of generations ("" for the other services).
func cliArgs(s Service, root, generations string) []string {
	switch s {
	case Bot:
		return []string{"gateway", "--root", root, "bot"}
	case Scheduler:
		return []string{"--root", root, "jobs", "scheduler"}
	}
	return []string{"--root", root, "engine", "launch", "--generations", generations}
}

// processType is the launchd `ProcessType` of s. The engine runs every
// turn and worker, and the scheduler every job run, so both are `Standard`:
// under `Background` their processes get only the efficiency cores and
// throttled disk reads, and on a busy Mac a request that reads a few config
// files waits for seconds. Every process launchd starts inherits this
// policy, and a process cannot drop it from inside
// (`setpriority(PRIO_DARWIN_PROCESS, 0, 0)` succeeds and changes nothing);
// only the policy a process starts with counts. The bot stays `Background`.
func processType(s Service) string {
	if s == Engine || s == Scheduler {
		return "Standard"
	}
	return "Background"
}

// RenderPlist is the launchd plist of s running program for root. The
// engine runs the Go coordinator of the default install root of
// generations: program (the stable `zdx`) runs `engine launch --generations
// DIR`, which starts the generation `current` names as its child.
//
// The agent runs through `zsh -c` rather than executing the binary
// directly: launchd sources no shell startup files, and `~/.zshenv` is where
// the provider API keys live. `exec` keeps launchd tracking the real
// process, so `KeepAlive` still works.
func (h *Host) RenderPlist(s Service, program, root string) string {
	return h.renderPlist(s, program, cliArgs(s, root, h.DefaultGenerations()), root)
}

func (h *Host) renderPlist(s Service, program string, cli []string, root string) string {
	words := []string{shellQuote(program)}
	for _, a := range cli {
		words = append(words, shellQuote(a))
	}
	var args strings.Builder
	for _, a := range []string{"/bin/zsh", "-c", "exec " + strings.Join(words, " ")} {
		fmt.Fprintf(&args, "        <string>%s</string>\n", xmlEscape(a))
	}
	exitTimeout := ""
	if s == Bot {
		exitTimeout = fmt.Sprintf("\n    <key>ExitTimeOut</key>\n    <integer>%d</integer>", botExitTimeoutSecs)
	}
	return `<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>` + xmlEscape(s.Label()) + `</string>
    <key>ProgramArguments</key>
    <array>
` + args.String() + `    </array>
    <key>WorkingDirectory</key>
    <string>` + xmlEscape(root) + `</string>
    <key>RunAtLoad</key>
    <true/>
    <key>KeepAlive</key>
    <true/>
    <key>ThrottleInterval</key>
    <integer>10</integer>` + exitTimeout + `
    <key>ProcessType</key>
    <string>` + processType(s) + `</string>
    <key>StandardOutPath</key>
    <string>` + xmlEscape(h.LogPath(s, false)) + `</string>
    <key>StandardErrorPath</key>
    <string>` + xmlEscape(h.LogPath(s, true)) + `</string>
    <key>EnvironmentVariables</key>
    <dict>
        <key>PATH</key>
        <string>` + xmlEscape(h.agentPath()) + `</string>
        <key>ZDX_HOME</key>
        <string>` + xmlEscape(h.ZdxHome) + `</string>
        <key>ZDX_BIN</key>
        <string>` + xmlEscape(h.DefaultProgram()) + `</string>
        <key>` + SupervisorEnv + `</key>
        <string>launchd</string>
    </dict>
</dict>
</plist>
`
}

// Launch is how an installed service starts, read back from its plist: the
// configuration launchd applies at the next start, not proof of what a
// running process was started with.
type Launch struct {
	// Root is the `--root` passed to the service.
	Root string
	// WorkingDirectory is where the service loads its config layers.
	WorkingDirectory string
	// ZdxHome is the plist's ZDX_HOME, if any.
	ZdxHome *string
	// Args are the service command's arguments after the program.
	Args []string
	// Generations is the engine's install root on the Go coordinator
	// (`engine launch --generations DIR`); "" for the Rust engine service.
	Generations string
	// ProcessType is the plist's launchd `ProcessType`; "" when it has none.
	ProcessType string
}

// InstalledLaunch reads the plist of s; nil, nil when it is not installed.
func (h *Host) InstalledLaunch(s Service) (*Launch, error) {
	path := h.PlistPath(s)
	if !isFile(path) {
		return nil, nil
	}
	b, err := os.ReadFile(path)
	if err == nil && !utf8.Valid(b) {
		err = errors.New("stream did not contain valid UTF-8")
	}
	if err != nil {
		return nil, fmt.Errorf("read %s: %w", path, err)
	}
	l, err := ParseLaunch(string(b))
	if err != nil {
		return nil, fmt.Errorf("parse %s: %w", path, err)
	}
	return l, nil
}

// ParseLaunch parses a plist RenderPlist wrote.
func ParseLaunch(plist string) (*Launch, error) {
	wd, ok := plistStringAfterKey(plist, "WorkingDirectory")
	if !ok {
		return nil, errors.New("missing WorkingDirectory")
	}
	l := &Launch{WorkingDirectory: wd}
	if home, ok := plistStringAfterKey(plist, "ZDX_HOME"); ok {
		l.ZdxHome = &home
	}
	l.ProcessType, _ = plistStringAfterKey(plist, "ProcessType")
	command, found := "", false
	for _, v := range plistStrings(plist) {
		if strings.HasPrefix(v, "exec ") {
			command, found = v, true
			break
		}
	}
	if !found {
		return nil, errors.New("missing service command")
	}
	for strings.HasPrefix(command, "exec ") {
		command = command[len("exec "):]
	}
	words, err := shellUnquoteWords(command)
	if err != nil {
		return nil, err
	}
	found = false
	for i, w := range words {
		if w == "--root" && i+1 < len(words) {
			l.Root, found = words[i+1], true
			break
		}
		if w == "--root" {
			break
		}
	}
	if !found {
		return nil, errors.New("service command has no --root")
	}
	if len(words) > 1 {
		l.Args = words[1:]
	}
	for i, w := range l.Args {
		if w == "--generations" && i+1 < len(l.Args) {
			l.Generations = l.Args[i+1]
		}
	}
	return l, nil
}

// IsOutdated reports whether the command arguments or the `ProcessType`
// are not the ones `install` writes now. They change only with the
// program's contract, as when the bot moved from `zdx-gateway --root ROOT
// bot` to `zdx-go gateway --root ROOT bot`, or the engine from `Background`
// to `Standard`; launchd keeps the loaded definition until the service is
// installed again. The program path is not compared: `install
// --program` may have set another one. An engine plist of the removed Rust
// engine service (`engine serve`, no install root) is outdated: a restart
// installs the Go coordinator of the default install root in its place. An
// engine on another install root keeps it.
func (l *Launch) IsOutdated(s Service) bool {
	if l.ProcessType != processType(s) {
		return true
	}
	want := cliArgs(s, l.Root, l.Generations)
	if len(want) != len(l.Args) {
		return true
	}
	for i := range want {
		if want[i] != l.Args[i] {
			return true
		}
	}
	return false
}

// OutdatedRoot is the installed root of s when its definition IsOutdated;
// "" when it is current or not installed.
func (h *Host) OutdatedRoot(s Service) (string, bool, error) {
	l, err := h.InstalledLaunch(s)
	if err != nil || l == nil {
		return "", false, err
	}
	return l.Root, l.IsOutdated(s), nil
}

func plistStrings(plist string) []string {
	var out []string
	rest := plist
	for {
		start := strings.Index(rest, "<string>")
		if start < 0 {
			break
		}
		after := rest[start+len("<string>"):]
		end := strings.Index(after, "</string>")
		if end < 0 {
			break
		}
		out = append(out, xmlUnescape(after[:end]))
		rest = after[end:]
	}
	return out
}

func plistStringAfterKey(plist, key string) (string, bool) {
	marker := "<key>" + key + "</key>"
	i := strings.Index(plist, marker)
	if i < 0 {
		return "", false
	}
	after := strings.TrimLeftFunc(plist[i+len(marker):], unicode.IsSpace)
	value, ok := strings.CutPrefix(after, "<string>")
	if !ok {
		return "", false
	}
	end := strings.Index(value, "</string>")
	if end < 0 {
		return "", false
	}
	return xmlUnescape(value[:end]), true
}

func xmlEscape(v string) string {
	return strings.NewReplacer("&", "&amp;", "<", "&lt;", ">", "&gt;").Replace(v)
}

func xmlUnescape(v string) string {
	v = strings.ReplaceAll(v, "&lt;", "<")
	v = strings.ReplaceAll(v, "&gt;", ">")
	return strings.ReplaceAll(v, "&amp;", "&")
}

// shellQuote wraps a value in single quotes for the `zsh -c` command.
func shellQuote(v string) string { return "'" + strings.ReplaceAll(v, "'", `'\''`) + "'" }

// shellUnquoteWords splits a command made of shellQuote'd words.
func shellUnquoteWords(command string) ([]string, error) {
	var words []string
	var cur strings.Builder
	inWord := false
	rs := []rune(command)
	for i := 0; i < len(rs); i++ {
		switch ch := rs[i]; {
		case ch == '\'':
			inWord = true
			closed := false
			for i++; i < len(rs); i++ {
				if rs[i] == '\'' {
					closed = true
					break
				}
				cur.WriteRune(rs[i])
			}
			if !closed {
				return nil, errors.New("unterminated quote in service command")
			}
		case ch == '\\' && inWord:
			i++
			if i >= len(rs) {
				return nil, errors.New("dangling escape in service command")
			}
			cur.WriteRune(rs[i])
		case ch == ' ':
			if inWord {
				words = append(words, cur.String())
				cur.Reset()
				inWord = false
			}
		default:
			inWord = true
			cur.WriteRune(ch)
		}
	}
	if inWord {
		words = append(words, cur.String())
	}
	return words, nil
}

// canonicalRoot resolves root as launchd needs it: absolute, with symlinks
// resolved (Rust `canonicalize`).
func canonicalRoot(root string) (string, error) {
	abs, err := filepath.Abs(root)
	if err == nil {
		abs, err = filepath.EvalSymlinks(abs)
	}
	if err != nil {
		return "", fmt.Errorf("resolve root %s: %w", root, err)
	}
	return abs, nil
}
