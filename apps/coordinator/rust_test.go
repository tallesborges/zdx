//go:build unix

package coordinator

import (
	"context"
	"encoding/json"
	"io"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"sync"
	"syscall"
	"testing"
	"time"
)

// Opt-in checks against real Rust runners (prebuilt zdx binaries; never
// built here). RealRunnerEnv is a protocol 2 runner with reconcile-turn;
// OldRunnersEnv a
// comma-separated list of real builds that do not speak it (a pilot
// without the check, a protocol 1 build, a release before the pilot).
// Unset skips; with StrictEnv set a skip fails.
const (
	RealRunnerEnv = "ZDX_SHARED_TEST_RUNNER"
	OldRunnersEnv = "ZDX_SHARED_TEST_OLD_RUNNERS"
	// NoReconcileRunnerEnv: a protocol 2 build from before reconcile-turn.
	NoReconcileRunnerEnv = "ZDX_SHARED_TEST_NO_RECONCILE_RUNNER"
	StrictEnv            = "ZDX_SHARED_TEST_STRICT"
)

func realRunner(t *testing.T) string {
	t.Helper()
	bin := os.Getenv(RealRunnerEnv)
	if bin == "" {
		missing(t, RealRunnerEnv+" not set")
	}
	return bin
}

func missing(t *testing.T, why string) {
	t.Helper()
	if os.Getenv(StrictEnv) != "" {
		t.Fatal(why)
	}
	t.Skip(why)
}

func sse(text string) string {
	quoted, _ := json.Marshal(text)
	return `event: message_start
data: {"type":"message_start","message":{"id":"m","type":"message","role":"assistant","content":[],"model":"claude-sonnet-5","stop_reason":null,"stop_sequence":null,"usage":{"input_tokens":10,"output_tokens":1}}}

event: content_block_start
data: {"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}

event: content_block_delta
data: {"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":` + string(quoted) + `}}

event: content_block_stop
data: {"type":"content_block_stop","index":0}

event: message_delta
data: {"type":"message_delta","delta":{"stop_reason":"end_turn","stop_sequence":null},"usage":{"output_tokens":5}}

event: message_stop
data: {"type":"message_stop"}

`
}

// realHome is a fixture with a mock Anthropic endpoint and a home whose
// default model it serves. before runs before each answer.
type realHome struct {
	*fixture
	mu       sync.Mutex
	requests []string
	// titles are the title helper's requests (serveTitles), answered
	// TITLE-SYNTHETIC and kept out of requests.
	titles []string
	env    []string
}

// titleMarker is in every title helper request (Rust title_generation).
const titleMarker = "Generate a short, descriptive thread title"

// serveTitles makes the home's title model the mock's, so a title helper
// runs on loopback (without it the default title model and its fallback
// each write a failed helper thread).
func (h *realHome) serveTitles(t *testing.T) {
	t.Helper()
	path := filepath.Join(h.home, "config.toml")
	b, err := os.ReadFile(path)
	if err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(path, append(b, []byte("title_model = \"anthropic:claude-sonnet-5\"\n")...), 0o600); err != nil {
		t.Fatal(err)
	}
}

func newRealHome(t *testing.T, before func(n int)) *realHome {
	h := &realHome{fixture: newFixture(t)}
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		body, _ := io.ReadAll(r.Body)
		if strings.Contains(string(body), titleMarker) {
			h.mu.Lock()
			h.titles = append(h.titles, string(body))
			h.mu.Unlock()
			w.Header().Set("Content-Type", "text/event-stream")
			io.WriteString(w, sse("TITLE-SYNTHETIC"))
			return
		}
		h.mu.Lock()
		h.requests = append(h.requests, string(body))
		n := len(h.requests)
		h.mu.Unlock()
		if before != nil {
			before(n)
		}
		w.Header().Set("Content-Type", "text/event-stream")
		io.WriteString(w, sse("ANSWER-"+strconv.Itoa(n)))
	}))
	t.Cleanup(srv.Close)
	if err := os.WriteFile(filepath.Join(h.home, "config.toml"), []byte("model = \"anthropic:claude-sonnet-5\"\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	h.env = []string{"PATH=/usr/bin:/bin", "HOME=" + h.dir, "TMPDIR=" + os.TempDir(),
		"ANTHROPIC_API_KEY=test-api-key", "ANTHROPIC_BASE_URL=" + srv.URL}
	return h
}

func (h *realHome) turn(runner, text string) Turn {
	t := h.fixture.turn(runner)
	t.Env, t.Text, t.HelloTimeout = h.env, text, 30*time.Second
	return t
}

func (h *realHome) count() int {
	h.mu.Lock()
	defer h.mu.Unlock()
	return len(h.requests)
}

// saved is the thread file's messages as role:text.
func (h *realHome) saved() []string {
	data, _ := os.ReadFile(filepath.Join(h.home, "threads", "thread-1.jsonl"))
	var out []string
	for _, line := range strings.Split(string(data), "\n") {
		var ev struct {
			Type, Role, Text, Kind string
		}
		if json.Unmarshal([]byte(line), &ev) != nil {
			continue
		}
		switch ev.Type {
		case "message":
			out = append(out, ev.Role+":"+ev.Text)
		case "notice":
			out = append(out, "notice:"+ev.Kind)
		}
	}
	return out
}

// Two turns of one new thread through a real protocol 2 runner: each is
// saved by the runner (the only thread writer), the second sees the first,
// the events arrive, and nothing is kept or left behind.
func TestRealRunnerSavesTurns(t *testing.T) {
	runner := realRunner(t)
	h := newRealHome(t, nil)
	for i, text := range []string{"MSG-1", "MSG-2"} {
		turn := h.turn(runner, text)
		var types []string
		turn.Emit = func(ev json.RawMessage) {
			var e struct{ Type string }
			_ = json.Unmarshal(ev, &e)
			types = append(types, e.Type)
		}
		out := run1(t, turn)
		want := "ANSWER-" + strconv.Itoa(i+1)
		if out.Result != Saved || out.Status != "completed" || out.FinalText != want {
			t.Fatalf("turn %d: %+v", i+1, out)
		}
		if len(types) == 0 || types[len(types)-1] != "turn_finished" {
			t.Fatalf("events %v", types)
		}
	}
	want := []string{"user:MSG-1", "assistant:ANSWER-1", "user:MSG-2", "assistant:ANSWER-2"}
	if got := h.saved(); strings.Join(got, "|") != strings.Join(want, "|") {
		t.Fatalf("saved %q", got)
	}
	h.mu.Lock()
	second := h.requests[1]
	h.mu.Unlock()
	if !strings.Contains(second, "MSG-1") || !strings.Contains(second, "ANSWER-1") {
		t.Fatal("the second request lacks the first turn")
	}
	if inputs, _ := Inputs(h.home); len(inputs) != 0 {
		t.Fatalf("kept %+v", inputs)
	}
	h.clean()
}

// killFirstRequest kills the runner (pid in $DIR/pid) while its first
// model request runs.
func killFirstRequest(h **realHome) func(int) {
	return func(n int) {
		if n != 1 {
			return
		}
		pid, _ := strconv.Atoi(strings.TrimSpace((*h).read("pid")))
		if pid > 0 {
			_ = syscall.Kill(pid, syscall.SIGKILL)
			time.Sleep(200 * time.Millisecond)
		}
	}
}

// pidWrapper runs the real runner, its chat turns with their pid in
// $DIR/pid.
func (h *realHome) pidWrapper(runner string) string {
	return h.script("case \" $* \" in *\" chat-turn \"*) echo $$ > \"$DIR/pid\";; esac\nexec '" + runner + "' \"$@\"\n")
}

// logs is every ZDX log file of the home (the runners' info logs).
func (h *realHome) logs() string {
	var out strings.Builder
	entries, _ := os.ReadDir(filepath.Join(h.home, "logs"))
	for _, e := range entries {
		b, _ := os.ReadFile(filepath.Join(h.home, "logs", e.Name()))
		out.Write(b)
	}
	return out.String()
}

func (h *realHome) threadBytes() string {
	b, _ := os.ReadFile(threadFile(h.home, "thread-1"))
	return string(b)
}

func count(items []string, item string) int {
	n := 0
	for _, it := range items {
		if it == item {
			n++
		}
	}
	return n
}

// lastUser is the last user text block of the last model request.
func (h *realHome) lastUserOfLastRequest() string {
	h.mu.Lock()
	body := h.requests[len(h.requests)-1]
	h.mu.Unlock()
	var req struct {
		Messages []struct {
			Role    string          `json:"role"`
			Content json.RawMessage `json:"content"`
		} `json:"messages"`
	}
	_ = json.Unmarshal([]byte(body), &req)
	for i := len(req.Messages) - 1; i >= 0; i-- {
		if req.Messages[i].Role == "user" {
			return string(req.Messages[i].Content)
		}
	}
	return ""
}

// A real runner killed after the go, while its model request runs (the
// message is saved, the turn has no outcome): the same runner reconciles
// under the lease and saves the turn's failure once; the input is
// recorded. A plain retry is refused; reconciling again writes nothing
// more; a rerun answers the saved message without sending it again, and
// the thread holds the message once and one answer.
func TestRealRunnerKilledDuringItsRequestIsRecordedAndRerunsOnce(t *testing.T) {
	runner := realRunner(t)
	var h *realHome
	h = newRealHome(t, killFirstRequest(&h))
	out := run1(t, h.turn(h.pidWrapper(runner), "hello"))
	if out.Result != Recorded || !strings.Contains(out.Reason, "its failure was saved") {
		t.Fatalf("%+v", out)
	}
	in := h.kept(StateRecorded)
	if got := strings.Join(h.saved(), "|"); got != "user:hello|notice:turn_failed" {
		t.Fatalf("saved %q", got)
	}
	h.clean()
	if _, err := Retry(context.Background(), h.turn(runner, ""), in.ID, false); err == nil {
		t.Fatal("a recorded input was sent again without --rerun")
	}
	before := h.threadBytes()
	for i := 0; i < 2; i++ {
		again, err := Reconcile(context.Background(), Turn{Home: h.home, Runner: runner, Env: h.env}, in.ID)
		if err != nil || again.Result != Recorded || strings.Contains(again.Reason, "its failure was saved") {
			t.Fatalf("reconcile %d: %+v %v", i+1, again, err)
		}
	}
	if h.threadBytes() != before || h.count() != 1 {
		t.Fatalf("reconciling again changed the thread or ran a request (%d)", h.count())
	}
	rerun := h.turn(runner, "")
	done, err := Retry(context.Background(), rerun, in.ID, true)
	if err != nil || done.Result != Saved || done.FinalText != "ANSWER-2" {
		t.Fatalf("%+v %v", done, err)
	}
	if !strings.Contains(h.lastUserOfLastRequest(), "hello") {
		t.Fatalf("the rerun answered %s", h.lastUserOfLastRequest())
	}
	saved := h.saved()
	if strings.Join(saved, "|") != "user:hello|notice:turn_failed|assistant:ANSWER-2" || count(saved, "user:hello") != 1 {
		t.Fatalf("saved %q", saved)
	}
	if inputs, _ := Inputs(h.home); len(inputs) != 0 {
		t.Fatalf("kept %+v", inputs)
	}
	h.clean()
}

// A runner that stops after the go before it saves the message (here a
// stand-in that takes the go and exits; its reconcile is the real one):
// nothing is in the thread, so nothing ran, and the input is not_started;
// a retry sends it as a new message, saved once.
func TestRealReconcileOfARunnerThatStoppedBeforeTheMessage(t *testing.T) {
	runner := realRunner(t)
	h := newRealHome(t, nil)
	stops := h.script("case \" $* \" in *\" reconcile-turn \"*) exec '" + runner + "' \"$@\";; esac\n" + helloAndGo + "exit 3\n")
	out := run1(t, h.turn(stops, "hello"))
	if out.Result != NotStarted || !strings.Contains(out.Reason, "nothing of the turn ran") {
		t.Fatalf("%+v", out)
	}
	in := h.kept(StateNotStarted)
	if h.count() != 0 || len(h.saved()) != 0 {
		t.Fatalf("requests %d, saved %q", h.count(), h.saved())
	}
	again, err := Retry(context.Background(), h.turn(runner, ""), in.ID, false)
	if err != nil || again.Result != Saved {
		t.Fatalf("%+v %v", again, err)
	}
	if got := strings.Join(h.saved(), "|"); got != "user:hello|assistant:ANSWER-1" {
		t.Fatalf("saved %q", got)
	}
}

// The answer is saved but the coordinator never learns it: the runner is
// killed as it reports turn_finished, or the coordinator stops before it
// removes the input (a pending input left behind). The thread's last line
// is the answer, which does not show the turn finished (a tool round cut
// mid-write looks the same): the input stays ambiguous, nothing runs
// again, the thread is unchanged, a retry is refused, and Discard drops
// it.
func TestRealReconcileKeepsAnUnreportedAnswerAmbiguous(t *testing.T) {
	runner := realRunner(t)
	check := func(t *testing.T, h *realHome, out Outcome, before string) {
		t.Helper()
		if out.Result != Ambiguous || !strings.Contains(out.Reason, "assistant message") {
			t.Fatalf("%+v", out)
		}
		if h.threadBytes() != before || h.count() != 1 {
			t.Fatalf("reconciling changed the thread or ran a request (%d)", h.count())
		}
		if got := strings.Join(h.saved(), "|"); got != "user:hello|assistant:ANSWER-1" {
			t.Fatalf("saved %q", got)
		}
		if _, err := Retry(context.Background(), h.turn(runner, ""), out.Input, true); err == nil {
			t.Fatal("an ambiguous input was sent again")
		}
		if err := Discard(h.home, out.Input); err != nil {
			t.Fatal(err)
		}
		if h.threadBytes() != before {
			t.Fatal("discard changed the thread")
		}
		h.clean()
	}
	t.Run("runner killed at turn_finished", func(t *testing.T) {
		h := newRealHome(t, nil)
		killer := h.script("case \" $* \" in *\" chat-turn \"*) ;; *) exec '" + runner + "' \"$@\";; esac\n" +
			"exec /usr/bin/python3 -c '\nimport os, signal, subprocess, sys\np = subprocess.Popen(sys.argv[1:], stdout=subprocess.PIPE, pass_fds=(3,))\nfor line in p.stdout:\n    if b\"turn_finished\" in line:\n        os.kill(p.pid, signal.SIGKILL)\n        os._exit(0)\n    sys.stdout.buffer.write(line); sys.stdout.flush()\n' '" + runner + "' \"$@\"\n")
		out := run1(t, h.turn(killer, "hello"))
		check(t, h, out, h.threadBytes())
	})
	t.Run("coordinator stopped before cleanup", func(t *testing.T) {
		h := newRealHome(t, nil)
		if out := run1(t, h.turn(runner, "hello")); out.Result != Saved {
			t.Fatalf("%+v", out)
		}
		since := 0
		stamp := now()
		left := Input{ID: "cafe", ThreadID: "thread-1", Root: h.root, Client: "service", Text: "hello",
			State: StatePending, Runner: runner, SinceLines: &since, CreatedAt: stamp, UpdatedAt: stamp}
		if err := save(h.home, left); err != nil {
			t.Fatal(err)
		}
		before := h.threadBytes()
		out, err := Reconcile(context.Background(), Turn{Home: h.home, Env: h.env}, "cafe")
		if err != nil {
			t.Fatal(err)
		}
		check(t, h, out, before)
	})
}

// A rerun never answers another message: once a later message follows the
// recorded one, the rerun is refused before it runs (no request, no
// thread change). A runner that cannot reconcile (a protocol 2 build from
// before reconcile-turn), and a thread that ends in a cut line, leave the
// input ambiguous and the thread unchanged.
func TestRealReconcileRefusesWhatItCannotTell(t *testing.T) {
	runner := realRunner(t)
	t.Run("a later message", func(t *testing.T) {
		var h *realHome
		h = newRealHome(t, killFirstRequest(&h))
		in := run1(t, h.turn(h.pidWrapper(runner), "hello"))
		if in.Result != Recorded {
			t.Fatalf("%+v", in)
		}
		if out := run1(t, h.turn(runner, "LATER")); out.Result != Saved {
			t.Fatalf("%+v", out)
		}
		before, requests := h.threadBytes(), h.count()
		out, err := Retry(context.Background(), h.turn(runner, ""), in.Input, true)
		if err != nil || out.Result != Recorded || !strings.Contains(out.Reason, "a later message follows") {
			t.Fatalf("%+v %v", out, err)
		}
		if h.threadBytes() != before || h.count() != requests {
			t.Fatal("a refused rerun changed the thread or ran a request")
		}
	})
	t.Run("a runner that cannot reconcile", func(t *testing.T) {
		old := os.Getenv(NoReconcileRunnerEnv)
		if old == "" {
			missing(t, NoReconcileRunnerEnv+" not set")
		}
		var h *realHome
		h = newRealHome(t, killFirstRequest(&h))
		out := run1(t, h.turn(h.pidWrapper(old), "hello"))
		if out.Result != Ambiguous || !strings.Contains(out.Reason, "cannot reconcile") {
			t.Fatalf("%+v", out)
		}
		in := h.kept(StateAmbiguous)
		if got := strings.Join(h.saved(), "|"); got != "user:hello" {
			t.Fatalf("saved %q", got)
		}
		if _, err := Retry(context.Background(), h.turn(runner, ""), in.ID, true); err == nil {
			t.Fatal("an ambiguous input was sent again")
		}
		// A runner that can reconcile settles it later.
		later, err := Reconcile(context.Background(), Turn{Home: h.home, Runner: runner, Env: h.env}, in.ID)
		if err != nil || later.Result != Recorded {
			t.Fatalf("%+v %v", later, err)
		}
	})
	t.Run("a cut last line", func(t *testing.T) {
		var h *realHome
		h = newRealHome(t, killFirstRequest(&h))
		in := run1(t, h.turn(h.pidWrapper(runner), "hello"))
		f, err := os.OpenFile(threadFile(h.home, "thread-1"), os.O_APPEND|os.O_WRONLY, 0)
		if err != nil {
			t.Fatal(err)
		}
		f.WriteString(`{"type":"message","role":"assis`)
		f.Close()
		before := h.threadBytes()
		out, err := Reconcile(context.Background(), Turn{Home: h.home, Runner: runner, Env: h.env}, in.Input)
		if err != nil || out.Result != Ambiguous || !strings.Contains(out.Reason, "cut line") {
			t.Fatalf("%+v %v", out, err)
		}
		if h.threadBytes() != before {
			t.Fatal("reconcile wrote after a cut line")
		}
	})
}

// Real builds that do not speak protocol 2 never get the go: nothing runs
// (no model request, no thread), the input is kept as not started, and a
// retry through a protocol 2 runner saves it once.
func TestRealOldRunnersNeverStart(t *testing.T) {
	runner := realRunner(t)
	list := os.Getenv(OldRunnersEnv)
	if list == "" {
		missing(t, OldRunnersEnv+" not set")
	}
	for _, old := range strings.Split(list, ",") {
		t.Run(filepath.Base(old), func(t *testing.T) {
			h := newRealHome(t, nil)
			out := run1(t, h.turn(old, "hello"))
			if out.Result != NotStarted {
				t.Fatalf("%+v", out)
			}
			t.Logf("refused: %s", out.Reason)
			in := h.kept(StateNotStarted)
			if h.count() != 0 || len(h.saved()) != 0 {
				t.Fatalf("an old runner ran: %d requests, saved %q", h.count(), h.saved())
			}
			h.clean()
			again, err := Retry(context.Background(), h.turn(runner, ""), in.ID, false)
			if err != nil || again.Result != Saved || again.FinalText != "ANSWER-1" {
				t.Fatalf("%+v %v", again, err)
			}
			if got := h.saved(); strings.Join(got, "|") != "user:hello|assistant:ANSWER-1" {
				t.Fatalf("saved %q", got)
			}
			if inputs, _ := Inputs(h.home); len(inputs) != 0 {
				t.Fatalf("kept %+v", inputs)
			}
		})
	}
}

// ZdxGoEnv names a prebuilt zdx-go (never built here) for the real-runner
// tests that run its chat TUI or its coordinator as a separate process.
const ZdxGoEnv = "ZDX_SHARED_TEST_ZDX_GO"

// savedOf is a thread's messages and interruptions, in file order.
func savedOf(h *realHome, thread string) []string {
	data, _ := os.ReadFile(threadFile(h.home, thread))
	var out []string
	for _, line := range strings.Split(string(data), "\n") {
		var ev struct{ Type, Role, Text string }
		if json.Unmarshal([]byte(line), &ev) != nil {
			continue
		}
		switch ev.Type {
		case "message":
			out = append(out, ev.Role+":"+ev.Text)
		case "interrupted":
			out = append(out, "interrupted")
		}
	}
	return out
}
