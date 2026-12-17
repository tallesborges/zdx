package miniapp

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"net/http"
	"net/url"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/tallesborges/zdx/apps/gateway/internal/share"
)

// fakeShares records calls and answers with its functions, like the Worker.
type fakeShares struct {
	mu     sync.Mutex
	calls  []string
	refs   []string
	html   [][]byte
	status func(ref string) (share.Status, error)
	create func(ctx context.Context, ref string, html []byte, expires string) (share.Status, error)
	update func(ref, link, replaces string, html []byte) (share.Status, error)
	expiry func(ref, link, expires string) (share.Status, error)
	revoke func(ref, link string) (share.Status, error)
}

func (f *fakeShares) record(op, ref string) {
	f.mu.Lock()
	f.calls = append(f.calls, op)
	f.refs = append(f.refs, ref)
	f.mu.Unlock()
}

func (f *fakeShares) Status(_ context.Context, ref string) (share.Status, error) {
	f.record("status", ref)
	return f.status(ref)
}

func (f *fakeShares) Create(ctx context.Context, ref string, html []byte, expires string) (share.Status, error) {
	f.record("create:"+expires, ref)
	f.mu.Lock()
	f.html = append(f.html, html)
	f.mu.Unlock()
	return f.create(ctx, ref, html, expires)
}

func (f *fakeShares) Update(_ context.Context, ref, link, replaces string, html []byte) (share.Status, error) {
	f.record("update", ref)
	f.mu.Lock()
	f.html = append(f.html, html)
	f.mu.Unlock()
	return f.update(ref, link, replaces, html)
}

func (f *fakeShares) SetExpiry(_ context.Context, ref, link, expires string) (share.Status, error) {
	f.record("expiry:"+expires, ref)
	return f.expiry(ref, link, expires)
}

func (f *fakeShares) Revoke(_ context.Context, ref, link string) (share.Status, error) {
	f.record("revoke", ref)
	return f.revoke(ref, link)
}

func (f *fakeShares) callList() []string {
	f.mu.Lock()
	defer f.mu.Unlock()
	return append([]string(nil), f.calls...)
}

const sharePage = "<!doctype html><title>Report</title><p>numbers</p>"

var testLink = "https://share.example.test/s/" + strings.Repeat("A", 43)

// revokeBody and expiryBody name the link on screen, as the sheet does.
var revokeBody = `{"url":"` + testLink + `"}`

func expiryBody(expires string) string {
	return `{"expires":"` + expires + `","url":"` + testLink + `"}`
}

func digest(data string) string {
	sum := sha256.Sum256([]byte(data))
	return hex.EncodeToString(sum[:])
}

func activeLink() share.Status {
	expires := time.Date(2026, 12, 23, 10, 0, 0, 0, time.UTC)
	return share.Status{Link: &share.Link{
		URL:       testLink,
		CreatedAt: time.Date(2026, 12, 16, 10, 0, 0, 0, time.UTC),
		ExpiresAt: &expires,
		SHA256:    digest(sharePage),
		SizeBytes: int64(len(sharePage)),
	}}
}

// shareFixture serves one HTML artifact (`report.html`) and one image from
// a temp dir, through the engine's resolve.
func shareFixture(t *testing.T, shares *fakeShares, configure ...func(*Config)) (*testServer, string) {
	t.Helper()
	dir := t.TempDir()
	page := filepath.Join(dir, "report.html")
	if err := os.WriteFile(page, []byte(sharePage), 0o600); err != nil {
		t.Fatal(err)
	}
	link := filepath.Join(dir, "link.html")
	if err := os.Symlink(page, link); err != nil {
		t.Fatal(err)
	}
	gone := filepath.Join(dir, "gone.html")
	engine := &fakeEngine{
		resolve: func(id, path string) (ResolvedArtifact, error) {
			switch path {
			case "report.html":
				return ResolvedArtifact{Path: page, Mime: "text/html", Filename: "report.html"}, nil
			case "link.html":
				return ResolvedArtifact{Path: link, Mime: "text/html", Filename: "link.html"}, nil
			case "photo.png":
				return ResolvedArtifact{Path: filepath.Join(dir, "photo.png"), Mime: "image/png", Filename: "photo.png"}, nil
			}
			return ResolvedArtifact{}, &EngineError{Code: CodeArtifactNotFound, Message: "Artifact not found"}
		},
		// The list names one HTML file that is gone, and the report.
		artifacts: func(string) (json.RawMessage, error) {
			return json.Marshal(map[string]any{"artifacts": []any{
				map[string]any{"path": gone, "mime": "text/html", "kind": "html", "exists": false},
				map[string]any{"path": page, "mime": "text/html", "kind": "html", "exists": true},
				map[string]any{"path": filepath.Join(dir, "old.png"), "mime": "image/png", "kind": "image", "exists": false},
			}})
		},
	}
	ts := newTestServer(t, engine, append([]func(*Config){func(cfg *Config) { cfg.Shares = shares }}, configure...)...)
	return ts, page
}

func TestShareRoutesNeedSharingSetUp(t *testing.T) {
	t.Parallel()
	ts, _ := shareFixture(t, nil, func(cfg *Config) { cfg.Shares = nil })
	got := ts.get("/api/threads/telegram-1/artifacts/share?path=report.html")
	expect(t, got, http.StatusServiceUnavailable, "")
	if !strings.Contains(got.body, "zdx share setup") {
		t.Fatalf("body %q", got.body)
	}
	for _, route := range []string{"create", "update", "expiry", "revoke"} {
		expect(t, ts.post("/api/threads/telegram-1/artifacts/share/"+route+"?path=report.html", `{}`), http.StatusServiceUnavailable, "")
	}
}

func TestShareStatusReadsTheWorkerForTheResolvedFile(t *testing.T) {
	t.Parallel()
	shares := &fakeShares{status: func(string) (share.Status, error) { return activeLink(), nil }}
	ts, page := shareFixture(t, shares)
	got := ts.get("/api/threads/telegram-1/artifacts/share?path=report.html")
	expect(t, got, http.StatusOK, "")
	if got.header.Get("Cache-Control") != "no-store" {
		t.Fatalf("Cache-Control %q", got.header.Get("Cache-Control"))
	}
	body := jsonOf(t, got.body)
	link := body["share"].(map[string]any)
	if link["url"] != activeLink().Link.URL || link["expires_at"] != "2026-12-23T10:00:00Z" || body["ended"] != nil {
		t.Fatalf("body %v", body)
	}
	if shares.refs[0] != share.Ref(page) {
		t.Fatalf("ref %q, want the resolved path's", shares.refs[0])
	}
	// `active` is fine for reading, as for the other artifact reads.
	expect(t, ts.get("/api/threads/active/artifacts/share?path=report.html"), http.StatusOK, "")

	expect(t, ts.get("/api/threads/telegram-1/artifacts/share?path=photo.png"), http.StatusUnprocessableEntity, "Only HTML artifacts can be shared.")
	expect(t, ts.get("/api/threads/telegram-1/artifacts/share?path=missing.html"), http.StatusNotFound, "Artifact not found")
	expect(t, ts.get("/api/threads/telegram-1/artifacts/share"), http.StatusBadRequest, "")
	if len(shares.callList()) != 2 {
		t.Fatalf("calls %v", shares.callList())
	}
}

func TestShareCreatePublishesExactlyTheVersionOnScreen(t *testing.T) {
	t.Parallel()
	shares := &fakeShares{create: func(_ context.Context, _ string, html []byte, _ string) (share.Status, error) {
		return activeLink(), nil
	}}
	ts, page := shareFixture(t, shares)
	path := "/api/threads/telegram-1/artifacts/share/create?path=report.html"

	got := ts.post(path, `{"expires":"7d","sha256":"`+digest(sharePage)+`"}`)
	expect(t, got, http.StatusCreated, "")
	if jsonOf(t, got.body)["share"].(map[string]any)["url"] != activeLink().Link.URL {
		t.Fatalf("body %s", got.body)
	}
	if calls := shares.callList(); len(calls) != 1 || calls[0] != "create:7d" || string(shares.html[0]) != sharePage || shares.refs[0] != share.Ref(page) {
		t.Fatalf("calls %v", calls)
	}

	// The file changed after the user opened it: nothing is published.
	expect(t, ts.post(path, `{"expires":"7d","sha256":"`+digest("older")+`"}`), http.StatusPreconditionFailed, "")
	if len(shares.callList()) != 1 {
		t.Fatalf("published a version the user did not see: %v", shares.callList())
	}
}

// updateBody names the link on screen, the version on screen, and the
// version the link showed, as the sheet does.
func updateBody(onScreen, linkShows string) string {
	return `{"url":"` + testLink + `","sha256":"` + digest(onScreen) + `","replaces":"` + digest(linkShows) + `"}`
}

// Update shared version publishes exactly the bytes on screen, read again
// from disk, to the link on screen, naming what the link showed.
func TestShareUpdatePublishesExactlyTheVersionOnScreen(t *testing.T) {
	t.Parallel()
	var gotLink, gotReplaces string
	shares := &fakeShares{update: func(_, link, replaces string, html []byte) (share.Status, error) {
		gotLink, gotReplaces = link, replaces
		status := activeLink()
		status.Link.SHA256 = digest(string(html))
		return status, nil
	}}
	ts, page := shareFixture(t, shares)
	path := "/api/threads/telegram-1/artifacts/share/update?path=report.html"

	got := ts.post(path, updateBody(sharePage, "an earlier version"))
	expect(t, got, http.StatusOK, "")
	if got.header.Get("Cache-Control") != "no-store" {
		t.Fatalf("Cache-Control %q", got.header.Get("Cache-Control"))
	}
	if link := jsonOf(t, got.body)["share"].(map[string]any); link["url"] != testLink || link["sha256"] != digest(sharePage) {
		t.Fatalf("body %s", got.body)
	}
	if calls := shares.callList(); len(calls) != 1 || calls[0] != "update" || string(shares.html[0]) != sharePage || shares.refs[0] != share.Ref(page) {
		t.Fatalf("calls %v", calls)
	}
	if gotLink != testLink || gotReplaces != digest("an earlier version") {
		t.Fatalf("named %q %q", gotLink, gotReplaces)
	}

	// The file changed again after the version on screen: nothing is published.
	if err := os.WriteFile(page, []byte(sharePage+"<p>later</p>"), 0o600); err != nil {
		t.Fatal(err)
	}
	expect(t, ts.post(path, updateBody(sharePage, "an earlier version")), http.StatusPreconditionFailed,
		"The file changed again after the version on screen. Update the preview, check the new version, then update the shared version.")
	if len(shares.callList()) != 1 {
		t.Fatalf("published a version the user did not see: %v", shares.callList())
	}

	// Each part of the request is required.
	for _, body := range []string{
		`{"url":"` + testLink + `","sha256":"` + digest(sharePage) + `"}`,
		`{"url":"` + testLink + `","replaces":"` + digest(sharePage) + `"}`,
		`{"sha256":"` + digest(sharePage) + `","replaces":"` + digest("x") + `"}`,
		`{"url":"` + testLink + `","sha256":"nope","replaces":"` + digest("x") + `"}`,
		`{"url":"` + testLink + `","sha256":"` + digest(sharePage) + `","replaces":"` + digest("x") + `","expires":"7d"}`,
	} {
		expect(t, ts.post(path, body), http.StatusBadRequest, "")
	}
	if len(shares.callList()) != 1 {
		t.Fatalf("the Worker was called for refused requests: %v", shares.callList())
	}
}

// Update has create's checks: the chat gate, a concrete thread, HTML only,
// no symlink, the size limit, and no gone file.
func TestShareUpdateHasTheChecksOfCreate(t *testing.T) {
	t.Parallel()
	shares := &fakeShares{update: func(string, string, string, []byte) (share.Status, error) { return activeLink(), nil }}
	ts, page := shareFixture(t, shares, func(cfg *Config) { cfg.Feedback = gate{allow: false} })
	body := updateBody(sharePage, "older")
	expect(t, ts.post("/api/threads/telegram-1/artifacts/share/update?path=report.html", body), http.StatusForbidden, "")
	expect(t, ts.post("/api/threads/TELEGRAM-1/artifacts/share/update?path=report.html", body), http.StatusBadRequest, "Invalid thread ID")
	expect(t, ts.post("/api/threads/active/artifacts/share/update?path=report.html", body), http.StatusBadRequest, "Reopen the thread from its chat to share.")
	expect(t, ts.do(http.MethodPost, "/api/threads/tui-thread/artifacts/share/update?path=report.html", strings.NewReader(body),
		map[string]string{"Content-Type": "application/json"}), http.StatusUnauthorized, "")
	expect(t, ts.post("/api/threads/tui-thread/artifacts/share/update?path=photo.png", body), http.StatusUnprocessableEntity, "")
	expect(t, ts.post("/api/threads/tui-thread/artifacts/share/update?path=link.html", body), http.StatusNotFound, "Artifact not found")
	gone := filepath.Join(filepath.Dir(page), "gone.html")
	expect(t, ts.post("/api/threads/tui-thread/artifacts/share/update?path="+url.QueryEscape(gone), body), http.StatusNotFound, "")
	if err := os.Truncate(page, share.MaxBytes+1); err != nil {
		t.Fatal(err)
	}
	expect(t, ts.post("/api/threads/tui-thread/artifacts/share/update?path=report.html", body), http.StatusRequestEntityTooLarge, "")
	if calls := shares.callList(); len(calls) != 0 {
		t.Fatalf("the Worker was called: %v", calls)
	}
}

func TestShareWritesCheckTheRequestBeforeTheWorker(t *testing.T) {
	t.Parallel()
	shares := &fakeShares{
		create: func(context.Context, string, []byte, string) (share.Status, error) { return activeLink(), nil },
		expiry: func(string, string, string) (share.Status, error) { return activeLink(), nil },
		revoke: func(string, string) (share.Status, error) { return share.Status{}, nil },
	}
	ts, _ := shareFixture(t, shares, func(cfg *Config) { cfg.Feedback = gate{allow: false} })
	valid := `{"expires":"7d","sha256":"` + digest(sharePage) + `"}`
	auth := "tma " + freshInitData(testUserID, time.Now())

	// The chat gate refuses this sender in a Telegram chat.
	expect(t, ts.post("/api/threads/telegram-1/artifacts/share/create?path=report.html", valid), http.StatusForbidden, "")
	expect(t, ts.post("/api/threads/telegram-1/artifacts/share/revoke?path=report.html", revokeBody), http.StatusForbidden, "")
	// An id the engine reads as chat 1's thread is gated as chat 1, or refused.
	for _, id := range []string{"%20telegram-1", "telegram-1%20", "TELEGRAM-1", "Telegram-1-topic-2", "telegram-01", "telegram-%2B1", "telegram-1%0A"} {
		expect(t, ts.post("/api/threads/"+id+"/artifacts/share/revoke?path=report.html", revokeBody), http.StatusBadRequest, "Invalid thread ID")
	}
	// A thread outside a chat has the Mini App allowlist only.
	expect(t, ts.post("/api/threads/tui-thread/artifacts/share/revoke?path=report.html", revokeBody), http.StatusOK, "")
	expect(t, ts.post("/api/threads/tui-thread/artifacts/share/revoke?path=report.html", `{}`), http.StatusBadRequest, "")

	expect(t, ts.post("/api/threads/active/artifacts/share/create?path=report.html", valid), http.StatusBadRequest, "Reopen the thread from its chat to share.")
	expect(t, ts.post("/api/threads/tui-thread/artifacts/share/create?path=report.html", `{"expires":"1y","sha256":"`+digest(sharePage)+`"}`), http.StatusBadRequest, "")
	expect(t, ts.post("/api/threads/tui-thread/artifacts/share/create?path=report.html", `{"expires":"7d"}`), http.StatusBadRequest, "")
	expect(t, ts.post("/api/threads/tui-thread/artifacts/share/create?path=report.html", `{"expires":"7d","sha256":"`+digest(sharePage)+`","url":"x"}`), http.StatusBadRequest, "")
	expect(t, ts.post("/api/threads/tui-thread/artifacts/share/create?path=report.html", valid+`{}`), http.StatusBadRequest, "")
	expect(t, ts.post("/api/threads/tui-thread/artifacts/share/expiry?path=report.html", expiryBody("forever")), http.StatusBadRequest, "")
	expect(t, ts.post("/api/threads/tui-thread/artifacts/share/expiry?path=report.html", `{"expires":"7d"}`), http.StatusBadRequest, "")
	expect(t, ts.post("/api/threads/tui-thread/artifacts/share/create?path=photo.png", valid), http.StatusUnprocessableEntity, "")
	expect(t, ts.do(http.MethodPost, "/api/threads/tui-thread/artifacts/share/create?path=report.html", strings.NewReader(valid),
		map[string]string{"Authorization": auth, "Content-Type": "text/plain"}), http.StatusUnsupportedMediaType, "")
	expect(t, ts.post("/api/threads/tui-thread/artifacts/share/create?path=report.html", `{"expires":"`+strings.Repeat("x", 5000)+`"}`), http.StatusRequestEntityTooLarge, "")
	expect(t, ts.do(http.MethodPost, "/api/threads/tui-thread/artifacts/share/create?path=report.html", strings.NewReader(valid),
		map[string]string{"Content-Type": "application/json"}), http.StatusUnauthorized, "")

	if calls := shares.callList(); len(calls) != 1 || calls[0] != "revoke" {
		t.Fatalf("the Worker was called for refused requests: %v", calls)
	}
}

func TestShareCreateRefusesFilesOverTheLimit(t *testing.T) {
	t.Parallel()
	shares := &fakeShares{create: func(context.Context, string, []byte, string) (share.Status, error) { return activeLink(), nil }}
	ts, page := shareFixture(t, shares)
	if err := os.Truncate(page, share.MaxBytes+1); err != nil {
		t.Fatal(err)
	}
	expect(t, ts.post("/api/threads/telegram-1/artifacts/share/create?path=report.html", `{"expires":"7d","sha256":"`+digest(sharePage)+`"}`),
		http.StatusRequestEntityTooLarge, "")
	if len(shares.callList()) != 0 {
		t.Fatal("uploaded an oversized file")
	}
}

// A second write for the same file while one runs gets a clear 409; the
// running one is not disturbed.
func TestShareWritesForOneFileRunOneAtATime(t *testing.T) {
	t.Parallel()
	entered := make(chan struct{})
	release := make(chan struct{})
	shares := &fakeShares{
		create: func(context.Context, string, []byte, string) (share.Status, error) {
			close(entered)
			<-release
			return activeLink(), nil
		},
		revoke: func(string, string) (share.Status, error) { return share.Status{}, nil },
	}
	ts, _ := shareFixture(t, shares)
	done := make(chan response, 1)
	go func() {
		done <- ts.post("/api/threads/telegram-1/artifacts/share/create?path=report.html", `{"expires":"7d","sha256":"`+digest(sharePage)+`"}`)
	}()
	<-entered
	expect(t, ts.post("/api/threads/telegram-1/artifacts/share/revoke?path=report.html", revokeBody), http.StatusConflict, "")
	close(release)
	expect(t, <-done, http.StatusCreated, "")
	expect(t, ts.post("/api/threads/telegram-1/artifacts/share/revoke?path=report.html", revokeBody), http.StatusOK, "")
}

func TestShareFailuresSayWhatToDo(t *testing.T) {
	t.Parallel()
	cases := []struct {
		err    error
		status int
		text   string
	}{
		{&share.Error{HTTPStatus: 409, Code: share.CodeAlreadyShared}, http.StatusConflict, "This file already has an active link."},
		{&share.Error{HTTPStatus: 409, Code: share.CodeNotShared}, http.StatusConflict, "This link is no longer active."},
		{&share.Error{HTTPStatus: 409, Code: share.CodeReplaced}, http.StatusConflict, "This link was replaced by a newer one."},
		{share.ErrForeignLink, http.StatusBadRequest, "That is not a link of this share service. Reopen Share."},
		{&share.Error{HTTPStatus: 409, Code: share.CodeConflict}, http.StatusConflict, "The link changed at the same time. Check it and try again."},
		{&share.Error{HTTPStatus: 401, Code: share.CodeUnauthorized}, http.StatusBadGateway, "The share service refused this server. Check the admin token in [telegram.share] and the Worker's ADMIN_TOKEN."},
		{&share.Error{HTTPStatus: 500, Code: "boom"}, http.StatusBadGateway, "The share service failed. Try again."},
		{errors.Join(share.ErrNoAnswer, errors.New("timeout")), http.StatusGatewayTimeout, "The share service did not answer. The change may still have happened; check the link state again."},
	}
	for _, c := range cases {
		shares := &fakeShares{expiry: func(string, string, string) (share.Status, error) { return share.Status{}, c.err }}
		ts, _ := shareFixture(t, shares)
		expect(t, ts.post("/api/threads/telegram-1/artifacts/share/expiry?path=report.html", expiryBody("30d")), c.status, c.text)
	}
	for _, c := range []struct {
		err    error
		status int
		text   string
	}{
		{&share.Error{HTTPStatus: 409, Code: share.CodeVersionChanged}, http.StatusConflict, "The link now shows another version, maybe updated from another device. Nothing was changed. Check the link, then update again if you still want to."},
		{share.ErrUpdateUnsupported, http.StatusNotImplemented, "This share service cannot update links yet: its Worker is older than this zdx. Rerun zdx share setup on the bot's machine to update it, or revoke this link and create a new one."},
		{&share.Error{HTTPStatus: 409, Code: share.CodeNotShared}, http.StatusConflict, "This link is no longer active."},
	} {
		shares := &fakeShares{update: func(string, string, string, []byte) (share.Status, error) { return share.Status{}, c.err }}
		ts, _ := shareFixture(t, shares)
		expect(t, ts.post("/api/threads/telegram-1/artifacts/share/update?path=report.html", updateBody(sharePage, "older")), c.status, c.text)
	}
	shares := &fakeShares{status: func(string) (share.Status, error) {
		return share.Status{}, errors.Join(share.ErrNoAnswer, errors.New("timeout"))
	}}
	ts, _ := shareFixture(t, shares)
	expect(t, ts.get("/api/threads/telegram-1/artifacts/share?path=report.html"), http.StatusGatewayTimeout, "The share service did not answer. Try again.")
}

// A file the thread lists as HTML but that is gone keeps its key, so its
// link can be read and revoked; it cannot get a new link or a new expiry.
func TestShareOfAGoneFileCanStillBeEnded(t *testing.T) {
	t.Parallel()
	shares := &fakeShares{
		status: func(string) (share.Status, error) { return activeLink(), nil },
		revoke: func(string, string) (share.Status, error) { return share.Status{}, nil },
		expiry: func(string, string, string) (share.Status, error) { return activeLink(), nil },
		create: func(context.Context, string, []byte, string) (share.Status, error) { return activeLink(), nil },
	}
	ts, page := shareFixture(t, shares)
	gone := filepath.Join(filepath.Dir(page), "gone.html")
	q := "?path=" + url.QueryEscape(gone)
	expect(t, ts.get("/api/threads/telegram-1/artifacts/share"+q), http.StatusOK, "")
	expect(t, ts.post("/api/threads/telegram-1/artifacts/share/revoke"+q, revokeBody), http.StatusOK, "")
	if refs := shares.refs; len(refs) != 2 || refs[0] != share.Ref(gone) || refs[1] != share.Ref(gone) {
		t.Fatalf("refs %v", refs)
	}
	expect(t, ts.post("/api/threads/telegram-1/artifacts/share/expiry"+q, expiryBody("7d")), http.StatusNotFound, "")
	expect(t, ts.post("/api/threads/telegram-1/artifacts/share/create"+q, `{"expires":"7d","sha256":"`+digest(sharePage)+`"}`), http.StatusNotFound, "")
	// Not listed, or listed but not HTML: no key.
	expect(t, ts.get("/api/threads/telegram-1/artifacts/share?path="+url.QueryEscape(filepath.Join(filepath.Dir(page), "other.html"))), http.StatusNotFound, "")
	expect(t, ts.get("/api/threads/telegram-1/artifacts/share?path="+url.QueryEscape(filepath.Join(filepath.Dir(page), "old.png"))), http.StatusNotFound, "")
	if len(shares.callList()) != 2 {
		t.Fatalf("calls %v", shares.callList())
	}
}

// A symlink is never read for a snapshot, even when the engine resolved it.
func TestShareCreateDoesNotFollowASymlink(t *testing.T) {
	t.Parallel()
	shares := &fakeShares{create: func(context.Context, string, []byte, string) (share.Status, error) { return activeLink(), nil }}
	ts, _ := shareFixture(t, shares)
	expect(t, ts.post("/api/threads/telegram-1/artifacts/share/create?path=link.html", `{"expires":"7d","sha256":"`+digest(sharePage)+`"}`), http.StatusNotFound, "Artifact not found")
	if len(shares.callList()) != 0 {
		t.Fatal("published through a symlink")
	}
}
