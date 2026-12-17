package ui

import (
	"errors"
	"fmt"
	"strings"
	"time"

	"charm.land/lipgloss/v2"
	"github.com/charmbracelet/x/ansi"

	"github.com/tallesborges/zdx/apps/monitor/internal/source"
	"github.com/tallesborges/zdx/apps/monitor/internal/wire"
)

func count(n int, one, many string) string {
	if n == 1 {
		return "1 " + one
	}
	return fmt.Sprintf("%d %s", n, many)
}

func sec(v uint64) time.Duration { return time.Duration(v) * time.Second }

// Below this size the layout cannot fit; the frame says so instead.
const minFrameWidth, minFrameHeight = 20, 6

// render is the frame, never wider or taller than the terminal.
func (m *Model) render() string {
	if m.width < minFrameWidth || m.height < minFrameHeight {
		return clipFrame("zdx monitor: terminal too small\nresize, or q to quit", m.width, m.height)
	}
	return clipFrame(m.renderFrame(), m.width, m.height)
}

func clipFrame(frame string, width, height int) string {
	if width <= 0 || height <= 0 {
		return ""
	}
	lines := strings.Split(frame, "\n")
	if len(lines) > height {
		lines = lines[:height]
	}
	for i, l := range lines {
		if ansi.StringWidth(l) > width {
			lines[i] = ansi.Truncate(l, width, "")
		}
	}
	return strings.Join(lines, "\n")
}

func (m *Model) renderFrame() string {
	if m.help {
		return m.renderHelp()
	}
	if m.transcript != nil {
		return m.renderTranscript()
	}
	w := m.contentWidth()
	lines := []string{m.tabBar(w)}
	if m.spacer() {
		lines = append(lines, "")
	}
	h := m.bodyHeight()
	body := m.renderTab(w, h)
	for i := 0; i < h; i++ {
		if i < len(body) {
			lines = append(lines, fit(body[i], w))
		} else {
			lines = append(lines, "")
		}
	}
	for _, l := range m.footerLines() {
		lines = append(lines, fit(l, w))
	}
	return strings.Join(lines, "\n")
}

func (m *Model) renderTab(w, h int) []string {
	switch m.tab {
	case tabAgents:
		return m.renderAgents(w, h)
	case tabThreads:
		return m.renderThreads(w, h)
	case tabServices:
		return m.renderServices(w, h)
	case tabJobs:
		return m.renderJobs(w, h)
	case tabUsage:
		return m.renderUsage(w, h)
	case tabLogs:
		return m.renderLogs(w, h)
	case tabBackground:
		return m.renderBackground(w, h)
	case tabConfig:
		return m.renderConfig(w, h)
	}
	return nil
}

// spacer is a blank row under the tab bar, on terminals tall enough.
func (m *Model) spacer() bool { return m.height >= 20 }

// pending is the body of a surface with no data yet: loading, or why it
// could not load.
func (m *Model) pending(k fetchKey, what string) []string {
	st := m.fetch[k]
	if st.err != nil {
		return []string{"", "  " + bad.Render("✗ Could not load "+what+": ") + oneLine(st.err.Error())}
	}
	if !st.everTried {
		return []string{"", "  " + dim.Render("Not loaded yet.")}
	}
	return []string{"", "  " + dim.Render(spinner(m.now())+" Loading "+what+"…")}
}

// connection is the footer's state of the engine service: whether
// the socket answers, not whether agents are busy (the Agents tab shows
// that). short drops the words for narrow terminals.
func (m *Model) connection(short bool) string {
	st := m.fetch[keyStatus]
	label := func(style lipgloss.Style, mark, text string) string {
		if short {
			return style.Render(mark)
		}
		return style.Render(mark + " " + text)
	}
	switch {
	case m.status != nil && len(m.missingViews()) > 0:
		return label(warn, "●", "connected, views missing")
	case m.status != nil:
		return label(ok, "●", "connected")
	case st.err != nil && errors.Is(st.err, wire.ErrNotRunning):
		return label(bad, "○", "disconnected")
	case st.err != nil:
		return label(bad, "○", "unreachable")
	}
	return label(dim, spinner(m.now()), "connecting")
}

// missingViews are the view capabilities the running service lacks.
func (m *Model) missingViews() []string {
	if m.status == nil {
		return nil
	}
	var missing []string
	for _, c := range []string{wire.CapMonitorViews, wire.CapThreadViews} {
		if !m.status.Has(c) {
			missing = append(missing, c)
		}
	}
	return missing
}

// scopeMismatch is the service's views root when it is not --root.
func (m *Model) scopeMismatch() (string, bool) {
	if m.status == nil || m.status.ViewsRoot == nil || sameDir(*m.status.ViewsRoot, m.opts.Root) {
		return "", false
	}
	return *m.status.ViewsRoot, true
}

// scopeAffects lists the tabs whose answers come from the views root.
func scopeAffects(t tab) bool { return t == tabUsage || t == tabConfig }

// badge is a tab's short count, when its data is loaded.
func (m *Model) badge(t tab) (string, bool) {
	switch t {
	case tabAgents:
		if m.agents.loaded {
			return fmt.Sprint(len(m.agents.rows)), false
		}
	case tabServices:
		if m.services != nil {
			for _, s := range m.services.Services {
				if serviceAlarm(s) {
					return "!", true
				}
			}
		}
	case tabJobs:
		if n := m.jobs.alarms(); n > 0 {
			return fmt.Sprintf("%d!", n), true
		}
	case tabBackground:
		if m.snapshot != nil {
			return fmt.Sprint(len(m.snapshot.BackgroundProcesses)), false
		}
	}
	return "", false
}

var shortLabels = [...]string{"Agents", "Threads", "Svcs", "Config", "Usage", "Jobs", "Procs", "Logs"}

// tabBar fits the tabs to width: full labels with badges, then without
// badges, then short labels.
func (m *Model) tabBar(width int) string {
	build := func(badges, short bool, numbers bool) string {
		var b strings.Builder
		for t := tab(0); t < tabCount; t++ {
			label := t.label()
			if short {
				label = shortLabels[t]
			}
			text := fmt.Sprintf("%d %s", t+1, label)
			badge, alarm := m.badge(t)
			if t == m.tab {
				if badges && badge != "" {
					text += " " + badge
				}
				b.WriteString(activeTab.Render(" " + text + " "))
				continue
			}
			if numbers {
				b.WriteString(" " + dim.Render(fmt.Sprintf("%d", t+1)) + " ")
				continue
			}
			b.WriteString(" " + dim.Render(fmt.Sprintf("%d", t+1)) + " " + label)
			if badges && badge != "" {
				style := dim
				if alarm {
					style = bad
				}
				b.WriteString(" " + style.Render(badge))
			}
			b.WriteString(" ")
		}
		return b.String()
	}
	for _, v := range []struct{ badges, short bool }{{true, false}, {false, false}, {true, true}, {false, true}} {
		if s := build(v.badges, v.short, false); ansi.StringWidth(s) <= width {
			return s
		}
	}
	return fit(build(true, false, true), width)
}

// footerLines are the key hints on the left and, on the right, how fresh
// the shown data is, the connection, and the help key. A stale surface gets
// its own line with the error.
func (m *Model) footerLines() []string {
	keys := tabKeys(m.tab)
	if m.transcript != nil {
		keys = []fetchKey{keyTranscript}
		if m.transcript.traj != nil {
			keys = []fetchKey{keyTrajectory}
		}
	}
	now := m.now()
	var lines []string
	for _, k := range keys {
		st := m.fetch[k]
		if st.err != nil && !st.fetched.IsZero() {
			lines = append(lines, " "+warn.Render(fmt.Sprintf("! Could not refresh %s: %s. Showing data from %s ago.", k, oneLine(st.err.Error()), span(now.Sub(st.fetched)))))
		}
	}
	w := m.contentWidth()
	fresh := ""
	if len(keys) > 0 {
		fresh = freshness(m.fetch[keys[0]], now)
	}
	scope, scopeShort := "", ""
	// A local read answers for --root, so only a socket answer can differ.
	fromSocket := len(keys) > 0 && m.fetch[keys[0]].origin == source.OriginSocket
	if root, ok := m.scopeMismatch(); ok && fromSocket && m.transcript == nil && scopeAffects(m.tab) {
		scope, scopeShort = warn.Render("! scope "+tildePath(root)), warn.Render("! scope")
	}
	help := keyStyle.Render("?") + " " + dim.Render("help")
	sep := dim.Render(" · ")
	join := func(parts ...string) string {
		var keep []string
		for _, p := range parts {
			if p != "" {
				keep = append(keep, p)
			}
		}
		return strings.Join(keep, sep) + " "
	}
	// Drop the least important parts until the right side leaves room for
	// some hints: freshness first, then the scope path (help has it), then
	// words. The scope mark and the connection dot always stay.
	conn, connShort := m.connection(false), m.connection(true)
	right := ""
	for _, r := range []string{
		join(fresh, scope, conn, help),
		join(scope, conn, help),
		join(scopeShort, conn, help),
		join(scopeShort, connShort, help),
		join(scopeShort, connShort),
		join(connShort),
	} {
		right = r
		if ansi.StringWidth(r) <= w-24 {
			break
		}
	}
	left := " " + m.hints(w-ansi.StringWidth(right)-3)
	gap := w - ansi.StringWidth(left) - ansi.StringWidth(right)
	return append(lines, left+strings.Repeat(" ", max(gap, 1))+right)
}

func freshness(st fetchState, now time.Time) string {
	origin := ""
	if st.origin == source.OriginLocal {
		origin = " · local read"
	}
	switch {
	case st.err != nil && st.fetched.IsZero():
		return bad.Render("load failed")
	case st.err != nil:
		return warn.Render("stale " + span(now.Sub(st.fetched)))
	case st.fetched.IsZero() && st.inflight:
		return dim.Render(spinner(now) + " loading")
	case st.fetched.IsZero():
		return ""
	case st.inflight:
		return dim.Render(spinner(now) + " refreshing" + origin)
	}
	return dim.Render("updated " + span(now.Sub(st.fetched)) + " ago" + origin)
}

// hint renders `key action` pairs.
func hint(pairs ...string) string { return hintFit(1<<30, pairs...) }

// hintFit renders as many whole `key action` pairs as fit in width.
func hintFit(width int, pairs ...string) string {
	out := ""
	for i := 0; i+1 < len(pairs); i += 2 {
		part := keyStyle.Render(pairs[i]) + " " + dim.Render(pairs[i+1])
		next := part
		if out != "" {
			next = out + "  " + part
		}
		if ansi.StringWidth(next) > width {
			break
		}
		out = next
	}
	return out
}

func (m *Model) hints(width int) string {
	if m.transcript != nil {
		switch {
		case m.transcript.traj != nil:
			return hintFit(width, "esc", "back", "j/k", "scroll", "r", "refresh")
		case m.transcript.pane != nil:
			return hintFit(width, "esc", "back", "j/k", "scroll")
		}
		return hintFit(width, "esc", "back", "n/p", "tools", "↵", "detail", "t", "thinking", "i", "timing", "G", "follow")
	}
	var tabHints []string
	switch m.tab {
	case tabAgents:
		tabHints = []string{"↵", "transcript"}
	case tabServices:
		if m.eval.confirm != nil {
			return hintFit(width, "y", "confirm", "esc", "cancel")
		}
		if m.services != nil && m.eval.pending == "" && m.fetch[keyServices].err == nil {
			if action := m.services.Eval.Action(); action != "" {
				key := "e"
				if m.svcList.id == "eval" {
					key = "↵"
				}
				tabHints = []string{key, action + " Eval"}
			}
		}
	case tabThreads:
		other := "workers"
		if m.threads.kind == "workers" {
			other = "all"
		}
		tabHints = []string{"↵", "transcript", "t", "show " + other}
	case tabUsage:
		tabHints = []string{"Q", "refresh quotas", "[ ]", "days", "m", "metric", "p", "split"}
	case tabJobs:
		tabHints = []string{"↵", "runs", "R", "run now"}
		if j := m.jobs.selectedJob(); j != nil && j.LastRun != nil && j.LastRun.ThreadID != nil {
			tabHints = append(tabHints, "t", "last thread")
		}
		switch {
		case m.jobs.confirm != nil:
			if m.jobs.confirm.once() {
				return hintFit(width, "y", "run and consume", "k", "test run", "esc", "cancel")
			}
			return hintFit(width, "y", "run", "esc", "cancel")
		case m.jobs.runs != nil:
			tabHints = []string{"↵", "thread", "R", "run now", "esc", "back"}
		}
	case tabLogs:
		tabHints = []string{"↵", "open", "l", "level", "/", "filter", "esc", "clear", "[ ]", "day", "G", "follow"}
		if m.logs.open {
			tabHints = []string{"esc", "back", "n/p", "next/previous", "j/k", "scroll"}
		}
	case tabConfig:
		switch c := &m.config; {
		case c.pick != nil:
			return hintFit(width, "↵", "open", "esc", "cancel")
		case c.edit != nil && c.edit.stage == stageLevel:
			return hintFit(width, "esc", "back")
		case c.edit != nil && c.edit.stage == stageAlternatives:
			return hintFit(width, "↵", "change", "a", "add", "d", "remove", "K/J", "move", "s", "check", "esc", "cancel")
		case c.edit != nil && c.edit.op == opAlternatives && (c.edit.stage == stagePick || c.edit.stage == stageConfirm):
			return hintFit(width, "esc", "back to the list")
		case c.edit != nil:
			return hintFit(width, "esc", "cancel")
		}
		// Only the keys that do something on the selected row.
		if r := m.config.selectedRow(); r != nil {
			st := r.setting
			switch {
			case st.Kind == "toggle" && r.mode < 0:
				tabHints = append(tabHints, "↵", "toggle")
			case r.mode >= 0:
				tabHints = append(tabHints, "↵", "primary", "e", "description", "l", "alternatives", "d", "delete")
			case st.Kind != "modes":
				tabHints = append(tabHints, "↵", "edit")
			}
			if st.Kind == "modes" {
				tabHints = append(tabHints, "a", "add mode")
			}
			switch here, known := setHere(st); {
			case (here || !known) && st.Kind == "modes":
				tabHints = append(tabHints, "x", "reset all modes")
			case here || !known:
				tabHints = append(tabHints, "x", "reset")
			}
		}
		if s := m.config.scope(); s != nil {
			if s.overrides() > 0 {
				tabHints = append(tabHints, "n", "next override")
			}
			tabHints = append(tabHints, "/", "switch workspace")
		}
	}
	return hintFit(width, append(tabHints, "q", "quit", "1-8", "tabs")...)
}

// helpLines list every key and the connection details.
func (m *Model) helpLines() []string {
	key := func(k, what string) string { return "    " + keyStyle.Render(pad(k, 24)) + what }
	out := []string{
		" " + title.Render("zdx monitor") + dim.Render(" · dashboard"),
		"",
		"  " + bold.Render("Everywhere"),
		key("1-8  tab  ← →", "switch tabs"),
		key("j k  ↑ ↓  wheel", "move"),
		key("pgup pgdn  ctrl+u/d", "page"),
		key("gg  G", "top, bottom"),
		key("r", "refresh this tab now"),
		key("?", "this help (esc closes)"),
		key("q  ctrl+c", "quit"),
		"",
		"  " + bold.Render("Tabs"),
		key("Agents  ↵", "open the selected run's transcript"),
		key("Threads  ↵  t", "open transcript · all threads or workers only"),
		key("Services  e  ↵", "start or stop Eval (↵ on its row) · y confirms · esc cancels"),
		key("Config  ↵ x n N /", "edit · reset · next/previous override (● rows) · switch workspace; opens on global"),
		key("Config modes  a e l d", "add a mode · description · alternatives (ordered) · delete one mode (warns if used)"),
		key("Config modes  ↵ x", "pick the mode's primary · x resets the whole list in this file"),
		key("Usage  Q  [ ]", "fetch quotas now · token window 1/7/30/90/365 days"),
		key("Usage  m  p", "daily chart: tokens, fresh input (includes cache writes), or requests · split by provider"),
		key("Jobs  ↵ R t", "run history · run now (asks first) · last run's thread"),
		key("Job runs  ↵ R esc", "open the run's thread · run now · back to the jobs"),
		key("Logs  ↵ l / esc [ ] G", "open entry · level · filter text · clear · older/newer day · follow"),
		key("Log entry  n p  esc", "next/previous entry · back to the list in the same place"),
		"",
		"  " + bold.Render("Transcript"),
		key("n p  tab", "next/previous tool"),
		key("↵", "tool detail (output, input)"),
		key("t", "expand/collapse thinking"),
		key("i", "timing (trajectory)"),
		key("G", "follow new activity"),
		key("esc", "back"),
		"",
		"  " + bold.Render("Connection"),
	}
	line := func(k, v string) { out = append(out, "    "+dim.Render(pad(k, 24))+v) }
	line("state", m.connection(false))
	line("project root", m.opts.Root)
	line("ZDX home", m.opts.Home)
	line("socket", source.SocketPath(m.opts.Home))
	if m.status != nil {
		line("protocol", fmt.Sprint(m.status.Version()))
		line("views root", orDash(str(m.status.ViewsRoot)))
		line("capabilities", strings.Join(m.status.Capabilities, ", "))
		line("tracked threads", fmt.Sprintf("%d (threads the service holds state for)", len(m.status.Threads)))
		if missing := m.missingViews(); len(missing) > 0 {
			line("", warn.Render("missing "+strings.Join(missing, ", ")+": update and restart the engine"))
		}
	} else if err := m.fetch[keyStatus].err; err != nil {
		line("status", bad.Render(oneLine(err.Error())))
		line("", dim.Render("live status unavailable: engine work and live worker state are not shown"))
	}
	if root, ok := m.scopeMismatch(); ok {
		out = append(out, "",
			"  "+warn.Render("Scope"),
			"    "+fmt.Sprintf("The service reads views for %s, not --root %s.", root, m.opts.Root),
			"    "+dim.Render("Usage and Config answer for the service's root; the footer of those tabs shows \"! scope\"."),
			"    "+dim.Render("To match, start the monitor with --root "+root+"."))
	}
	out = append(out, "",
		"  "+bold.Render("Data sources"),
		"    "+dim.Render("Views come from the engine socket while it answers (status within "+span(wire.ProbeTimeout)+"). Otherwise"),
		"    "+dim.Render("`zdx views --local` builds them from files on disk for --root (footer \"local read\") and"),
		"    "+dim.Render("changes nothing: no index sync, no cache write, no marker cleanup. Thread lists are the index"),
		"    "+dim.Render("as last updated; usage counts changed threads in memory (refreshed every 5m); no live workers."),
		"    "+dim.Render("Config parts of a root whose config does not load within 2s show as unavailable, with the reason."),
		"    "+dim.Render("Threads: CTX is the input tokens of each thread's last request (cache included) against that"),
		"    "+dim.Render("model's limit, as the thread index last recorded it: a percent, the tokens when the limit is"),
		"    "+dim.Render("unknown, or — with no reading. The selected thread's Context is read from its file, and its"),
		"    "+dim.Render("row shows that newer reading."),
		"    "+dim.Render("Services: read as `zdx service status --json` reads them. Jobs: `zdx jobs list --scheduler --json`;"),
		"    "+dim.Render("Logs from $ZDX_HOME/logs. Quotas from oauth.json and each provider. Writes only on confirm:"),
		"    "+dim.Render("Eval on demand (`zdx service status eval`), Config edits and Jobs R (`zdx jobs run`, detached)."),
		"    "+dim.Render("Not here yet: launchd controls, bg kill, job model edit (use the zdx CLI),"),
		"    "+dim.Render("full thread browse and filters."),
	)
	return out
}

func (m *Model) renderHelp() string {
	lines := m.helpLines()
	h := max(m.height-1, 1)
	m.helpScroll.clamp(len(lines), h)
	view := lines[m.helpScroll.offset:min(m.helpScroll.offset+h, len(lines))]
	out := make([]string, 0, m.height)
	for _, l := range view {
		out = append(out, fit(l, m.contentWidth()))
	}
	for len(out) < h {
		out = append(out, "")
	}
	right := m.connection(false) + " "
	left := " " + hint("esc", "close", "j/k", "scroll")
	out = append(out, left+strings.Repeat(" ", max(m.contentWidth()-ansi.StringWidth(left)-ansi.StringWidth(right), 1))+right)
	return strings.Join(out, "\n")
}
