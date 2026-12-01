package secret

import (
	"bufio"
	"context"
	"encoding/base64"
	"encoding/json"
	"fmt"
	"net"
	"net/http"
	"net/http/httptest"
	"os"
	"os/exec"
	"path/filepath"
	"regexp"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/tallesborges/zdx/apps/shared/protocol"
)

func TestParseField(t *testing.T) {
	t.Parallel()
	good := map[string]Field{
		"e12=ask:password":                 {Target: "e12", Kind: "password"},
		"f3e4=ask:card-cvv":                {Target: "f3e4", Kind: "card-cvv"},
		"css=input[name=pw]=ask:pin":       {Target: "css=input[name=pw]", Kind: "pin"},
		"css=#otp=ask:otp":                 {Target: "css=#otp", Kind: "otp"},
		"css=a=b=ask:card-expiry":          {Target: "css=a=b", Kind: "card-expiry"},
		"e1=ask:card-number":               {Target: "e1", Kind: "card-number"},
		"css=[data-x=\"y\"]=ask:otp":       {Target: `css=[data-x="y"]`, Kind: "otp"},
		"css=input:nth-of-type(2)=ask:pin": {Target: "css=input:nth-of-type(2)", Kind: "pin"},
	}
	for raw, want := range good {
		got, err := ParseField(raw)
		if err != nil || got != want {
			t.Errorf("%s: %+v, %v", raw, got, err)
		}
	}
	for _, raw := range []string{"e12", "e12=password", "=ask:password", "e12=ask:email", "E12=ask:otp", "css==ask:otp", "e 1=ask:otp"} {
		if _, err := ParseField(raw); err == nil {
			t.Errorf("%s: accepted", raw)
		}
	}
}

func TestAppendJSONStringMatchesEncodingJSON(t *testing.T) {
	t.Parallel()
	for _, s := range []string{"", "plain", `q"uo\te`, "tab\tnl\nnul\x00", "ünïcødé 🔑", "<>&"} {
		got := appendJSONString(nil, []byte(s))
		var back string
		if err := json.Unmarshal(got, &back); err != nil || back != s {
			t.Errorf("%q -> %s -> %q, %v", s, got, back, err)
		}
	}
}

func TestLeaseAndTaint(t *testing.T) {
	t.Parallel()
	home := t.TempDir()
	release, err := takeLease(home, "shop", time.Now().Add(time.Minute))
	if err != nil {
		t.Fatal(err)
	}
	path := filepath.Join(LeaseDir(home), fmt.Sprintf("active-%d.json", os.Getpid()))
	data, err := os.ReadFile(path)
	if err != nil {
		t.Fatal(err)
	}
	var l lease
	if json.Unmarshal(data, &l) != nil || l.PID != os.Getpid() || l.Session != "shop" {
		t.Fatalf("lease: %s", data)
	}
	release()
	if _, err := os.Stat(path); !os.IsNotExist(err) {
		t.Fatalf("lease left behind: %v", err)
	}
	if err := taint(home, "a/b c"); err != nil {
		t.Fatal(err)
	}
	if _, err := os.Stat(filepath.Join(LeaseDir(home), "tainted-a_b_c")); err != nil {
		t.Fatal(err)
	}
}

func TestFillRefusesBadOptionsBeforeTouchingAnything(t *testing.T) {
	t.Parallel()
	base := Options{CDP: "http://127.0.0.1:9", Fields: []Field{{Target: "css=#pw", Kind: "password"}}, Submit: "css=#go", ThreadID: "t", TTL: time.Minute, Home: t.TempDir()}
	cases := map[string]func(o *Options){
		"no submit":           func(o *Options) { o.Submit = "" },
		"ref without session": func(o *Options) { o.Fields[0].Target = "e12" },
		"no thread":           func(o *Options) { o.ThreadID = "" },
		"no cdp":              func(o *Options) { o.CDP = "" },
		"long timeout":        func(o *Options) { o.TTL = time.Hour },
	}
	for name, mutate := range cases {
		o := base
		o.Fields = append([]Field(nil), base.Fields...)
		mutate(&o)
		if res := Fill(context.Background(), o); res.OK || res.Error != ErrUsage {
			t.Errorf("%s: %+v", name, res)
		}
	}
	o := base
	o.CDP = "http://192.0.2.1:9222"
	if res := Fill(context.Background(), o); res.OK || !strings.Contains(res.Message, "not on this machine") {
		t.Errorf("remote cdp: %+v", res)
	}
}

// fakeRelay is an engine socket that answers status and one
// secret_request, sealing values to the helper's key as the Mini App does.
type fakeRelay struct {
	home   string
	values map[string]string // field label -> value
	deny   bool
	mu     sync.Mutex
	req    protocol.SecretRequest
	result protocol.SecretResult
	done   chan struct{}
}

func startRelay(t *testing.T, values map[string]string, deny bool) *fakeRelay {
	t.Helper()
	home, err := os.MkdirTemp("", "zs")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { os.RemoveAll(home) })
	if err := os.MkdirAll(filepath.Join(home, "run"), 0o700); err != nil {
		t.Fatal(err)
	}
	ln, err := net.Listen("unix", protocol.SocketPath(home))
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { ln.Close() })
	f := &fakeRelay{home: home, values: values, deny: deny, done: make(chan struct{})}
	go func() {
		for {
			conn, err := ln.Accept()
			if err != nil {
				return
			}
			go f.serve(t, conn)
		}
	}()
	return f
}

func (f *fakeRelay) serve(t *testing.T, conn net.Conn) {
	defer conn.Close()
	r := bufio.NewReader(conn)
	line, err := r.ReadBytes('\n')
	if err != nil {
		return
	}
	var head struct {
		Op string `json:"op"`
	}
	_ = json.Unmarshal(line, &head)
	w := func(v any) { data, _ := json.Marshal(v); _, _ = conn.Write(append(data, '\n')) }
	switch head.Op {
	case "status":
		w(map[string]any{"reply": "status", "report": map[string]any{"protocol": 2, "capabilities": []string{protocol.CapSecretRelay}, "settled": true, "threads": []any{}}})
	case protocol.OpSecretRequest:
		var req protocol.SecretRequest
		_ = json.Unmarshal(line, &req)
		f.mu.Lock()
		f.req = req
		f.mu.Unlock()
		id := "s_AAAAAAAAAAAAAAAAAAAAAA"
		w(map[string]any{"reply": "secret_pending", "id": id, "expires_at": time.Now().Add(time.Minute).Unix()})
		if f.deny {
			w(map[string]any{"reply": "secret_denied"})
			return
		}
		pub, _ := base64.RawURLEncoding.DecodeString(req.PublicKey)
		var vals [][]byte
		for _, field := range req.Fields {
			vals = append(vals, []byte(f.values[field.Label]))
		}
		sealed, err := seal(pub, id, req.Origin, vals)
		if err != nil {
			t.Error(err)
			return
		}
		w(map[string]any{"reply": "secret_answer", "sealed": sealed})
		res, err := r.ReadBytes('\n')
		if err == nil {
			f.mu.Lock()
			_ = json.Unmarshal(res, &f.result)
			f.mu.Unlock()
		}
		close(f.done)
	}
}

// realBrowser starts a Chromium-family browser for the opt-in test:
// ZDX_SECRET_TEST_BROWSER names its executable (for example Brave Origin's
// or Chrome's binary inside the app bundle).
func realBrowser(t *testing.T) string {
	t.Helper()
	bin := os.Getenv("ZDX_SECRET_TEST_BROWSER")
	if bin == "" {
		t.Skip("set ZDX_SECRET_TEST_BROWSER to a Chromium-family browser binary to run the real browser test")
	}
	profile := t.TempDir()
	cmd := exec.Command(bin, "--headless", "--user-data-dir="+profile, "--remote-debugging-port=0", "--no-first-run",
		"--use-mock-keychain", "--password-store=basic", "about:blank")
	if err := cmd.Start(); err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = cmd.Process.Kill(); _ = cmd.Wait() })
	for range 100 {
		data, err := os.ReadFile(filepath.Join(profile, "DevToolsActivePort"))
		if err == nil {
			if port, _, ok := strings.Cut(string(data), "\n"); ok && port != "" {
				return "http://127.0.0.1:" + port
			}
		}
		time.Sleep(100 * time.Millisecond)
	}
	t.Fatal("the browser wrote no DevToolsActivePort")
	return ""
}

type site struct {
	srv  *httptest.Server
	mu   sync.Mutex
	post map[string]string
}

func startSite(t *testing.T) *site {
	t.Helper()
	s := &site{post: map[string]string{}}
	mux := http.NewServeMux()
	page := func(body string) http.HandlerFunc {
		return func(w http.ResponseWriter, r *http.Request) {
			w.Header().Set("Content-Type", "text/html; charset=utf-8")
			fmt.Fprint(w, body)
		}
	}
	mux.HandleFunc("/login", page(`<!doctype html><title>Sign in</title>
<form action="/done" method="post"><label for="u">Username</label><input id="u" name="u">
<label for="pw">Password</label><input id="pw" name="pw" type="password">
<button id="go">Sign in</button></form>`))
	mux.HandleFunc("/stay", page(`<!doctype html><title>Stay</title>
<label for="pw">Password</label><input id="pw" type="password"><button id="go" type="button">Check</button>`))
	mux.HandleFunc("/card", page(`<!doctype html><title>card</title><form action="/done" method="post">
<label for="cvc">CVC</label><input id="cvc" name="cvc" autocomplete="cc-csc"><button id="pay">Pay</button></form>`))
	mux.HandleFunc("/done", func(w http.ResponseWriter, r *http.Request) {
		_ = r.ParseForm()
		s.mu.Lock()
		for k := range r.PostForm {
			s.post[k] = r.PostForm.Get(k)
		}
		s.mu.Unlock()
		page(`<!doctype html><title>Done</title><p>done</p>`)(w, r)
	})
	s.srv = httptest.NewServer(mux)
	t.Cleanup(s.srv.Close)
	mux.HandleFunc("/shop", page(`<!doctype html><title>Shop</title><p>Pay</p>
<iframe src="`+strings.Replace(s.srv.URL, "127.0.0.1", "localhost", 1)+`/card" width="400" height="200"></iframe>`))
	return s
}

func (s *site) posted(k string) string {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.post[k]
}

func openTab(t *testing.T, cdp, url string) {
	t.Helper()
	ctx, cancel := context.WithTimeout(context.Background(), 20*time.Second)
	defer cancel()
	c, err := connectCDP(ctx, cdp)
	if err != nil {
		t.Fatal(err)
	}
	defer c.close()
	if err := c.call(ctx, "", "Target.createTarget", map[string]any{"url": url}, nil); err != nil {
		t.Fatal(err)
	}
	time.Sleep(1500 * time.Millisecond)
}

func TestRealBrowserFillsWithoutShowingTheValue(t *testing.T) {
	cdp := realBrowser(t)
	s := startSite(t)
	openTab(t, cdp, s.srv.URL+"/login")
	openTab(t, cdp, s.srv.URL+"/shop")
	openTab(t, cdp, s.srv.URL+"/stay")
	const password, cvc = `pa"ss\wörd 🔑`, "737"
	ctx, cancel := context.WithTimeout(context.Background(), 2*time.Minute)
	defer cancel()

	relay := startRelay(t, map[string]string{"Password": password, "CVC": cvc}, false)
	opts := Options{CDP: cdp, Fields: []Field{{Target: "css=form #pw", Kind: "password"}}, Submit: "css=#go[id=go]:not([type])", ThreadID: "thread-1",
		Home: relay.home, TTL: time.Minute, Settle: 5 * time.Second, PlaywrightCLI: []string{"false"}, Progress: &strings.Builder{}}
	res := Fill(ctx, opts)
	if !res.OK || !res.Submitted || res.Request == "" || res.Fields[0].Label != "Password" || !res.Fields[0].Filled {
		t.Fatalf("login: %+v", res)
	}
	if got := s.posted("pw"); got != password {
		t.Fatalf("the site got %q", got)
	}
	out, _ := json.Marshal(res)
	if strings.Contains(string(out), "ss\\") || strings.Contains(string(out), "wörd") || strings.Contains(opts.Progress.(*strings.Builder).String(), "wörd") {
		t.Fatalf("result shows the value: %s", out)
	}
	<-relay.done
	if relay.result.Result != protocol.SecretFilled || relay.req.Origin != s.srv.URL || relay.req.URL != s.srv.URL+"/login" || relay.req.Title != "Sign in" {
		t.Fatalf("relay saw %+v / %+v", relay.req, relay.result)
	}
	if _, err := os.Stat(taintPath(relay.home, "")); err != nil {
		t.Fatalf("no taint: %v", err)
	}
	if leases, _ := filepath.Glob(filepath.Join(LeaseDir(relay.home), "active-*")); len(leases) != 0 {
		t.Fatalf("lease left: %v", leases)
	}

	// A field that stays in the page is emptied after the settle wait.
	relay = startRelay(t, map[string]string{"Password": password}, false)
	opts.Home, opts.Fields, opts.Submit, opts.Settle = relay.home, []Field{{Target: "css=#pw:not([name])", Kind: "password"}}, "css=button[type=button]", time.Second
	res = Fill(ctx, opts)
	if !res.OK || res.ClearedAfterSubmit != 1 {
		t.Fatalf("stay: %+v", res)
	}

	// css= looks at top frames only.
	relay = startRelay(t, map[string]string{"CVC": cvc}, false)
	opts.Home, opts.Fields, opts.Submit, opts.Settle = relay.home, []Field{{Target: "css=#cvc", Kind: "card-cvv"}}, "css=#pay", 5*time.Second
	if res = Fill(ctx, opts); res.OK || res.Error != ErrTargetNotFound {
		t.Fatalf("css in a frame must not match (top frames only): %+v", res)
	}

	// Card data inside a cross-site frame, through snapshot refs (a fake
	// playwright-cli tags the elements).
	exe, err := os.Executable()
	if err != nil {
		t.Fatal(err)
	}
	refs, _ := json.Marshal(map[string]string{"f2e3": "#cvc", "f2e4": "#pay"})
	t.Setenv("ZDX_SECRET_FAKE_PWCLI", cdp)
	t.Setenv("ZDX_SECRET_FAKE_REFS", string(refs))
	relay = startRelay(t, map[string]string{"CVC": cvc}, false)
	opts.Home, opts.Session, opts.PlaywrightCLI = relay.home, "shop", []string{exe}
	opts.Fields, opts.Submit = []Field{{Target: "f2e3", Kind: "card-cvv"}}, "f2e4"
	res = Fill(ctx, opts)
	if !res.OK || res.Origin != s.srv.URL || res.Fields[0].Label != "CVC" {
		t.Fatalf("frame: %+v", res)
	}
	if got := s.posted("cvc"); got != cvc {
		t.Fatalf("the frame's site got %q", got)
	}
	if f := relay.req.Fields[0]; f.FrameOrigin != strings.Replace(s.srv.URL, "127.0.0.1", "localhost", 1) || f.InputType != "" {
		t.Fatalf("frame field: %+v", f)
	}

	// Kind checks: a password never goes into a text input.
	openTab(t, cdp, s.srv.URL+"/login")
	relay = startRelay(t, nil, true)
	opts.Home, opts.Session, opts.Fields, opts.Submit = relay.home, "", []Field{{Target: "css=#u", Kind: "password"}}, "css=form #go"
	if res = Fill(ctx, opts); res.OK || res.Error != ErrFieldNotAllow {
		t.Fatalf("password into text: %+v", res)
	}

	// A denial leaves the field empty.
	opts.Fields = []Field{{Target: "css=form #pw", Kind: "password"}}
	if res = Fill(ctx, opts); res.OK || res.Error != ErrDenied || res.Fields[0].Filled {
		t.Fatalf("denied: %+v", res)
	}
}

// TestMain runs the fake playwright-cli when the real browser test starts
// this binary as one: it tags the element a ref names (through
// ZDX_SECRET_FAKE_REFS, ref -> CSS selector in any frame) with the nonce in
// the eval function, as `playwright-cli eval` would.
func TestMain(m *testing.M) {
	if cdp := os.Getenv("ZDX_SECRET_FAKE_PWCLI"); cdp != "" && len(os.Args) > 2 && os.Args[len(os.Args)-3] == "--raw" {
		os.Exit(fakePlaywright(cdp, os.Args[len(os.Args)-2], os.Args[len(os.Args)-1]))
	}
	os.Exit(m.Run())
}

func fakePlaywright(cdp, fn, ref string) int {
	var refs map[string]string
	_ = json.Unmarshal([]byte(os.Getenv("ZDX_SECRET_FAKE_REFS")), &refs)
	nonce := regexp.MustCompile(`"data-zdx-secret", "([0-9a-f]+)"`).FindStringSubmatch(fn)
	if refs[ref] == "" || nonce == nil {
		fmt.Println("### Error\nRef " + ref + " not found")
		return 1
	}
	ctx, cancel := context.WithTimeout(context.Background(), 20*time.Second)
	defer cancel()
	b, err := openBrowser(ctx, cdp)
	if err != nil {
		fmt.Println(err)
		return 1
	}
	defer b.close()
	found, err := b.find(ctx, refs[ref], false)
	if err != nil || len(found) != 1 {
		fmt.Println("### Error\nRef "+ref+" not found", err, len(found))
		return 1
	}
	obj, err := b.resolve(ctx, found[0])
	if err != nil {
		fmt.Println(err)
		return 1
	}
	if _, err := b.fn(ctx, found[0], obj, `function () { this.setAttribute("data-zdx-secret", "`+nonce[1]+`"); return true; }`); err != nil {
		fmt.Println(err)
		return 1
	}
	fmt.Println("true")
	return 0
}
