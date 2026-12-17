package miniapp

import (
	"context"
	"encoding/json"
	"io"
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

// Opt-in: the share routes against a running share Worker with local R2,
// started from apps/share with
//
//	bunx wrangler dev --local --ip 127.0.0.1 --port 8789 \
//	  --var PUBLIC_ORIGIN:http://127.0.0.1:8789 --var ADMIN_TOKEN:<token>
//
// then SHARE_WORKER_TEST_URL=http://127.0.0.1:8789 SHARE_WORKER_TEST_TOKEN=<token>.
// Only a loopback Worker is accepted, so this never touches a deployed one.
const (
	shareWorkerURLEnv   = "SHARE_WORKER_TEST_URL"
	shareWorkerTokenEnv = "SHARE_WORKER_TEST_TOKEN"
)

func realShareClient(t *testing.T) *share.Client {
	t.Helper()
	base, token := os.Getenv(shareWorkerURLEnv), os.Getenv(shareWorkerTokenEnv)
	if base == "" || token == "" {
		t.Skipf("set %s and %s to run against a local share Worker", shareWorkerURLEnv, shareWorkerTokenEnv)
	}
	parsed, err := url.Parse(base)
	if err != nil || parsed.Scheme != "http" || (parsed.Hostname() != "127.0.0.1" && parsed.Hostname() != "localhost") {
		t.Fatalf("%s must be a local http Worker, got %q", shareWorkerURLEnv, base)
	}
	client, err := share.New(base, token)
	if err != nil {
		t.Fatal(err)
	}
	return client
}

type realStatus struct {
	Share *struct {
		URL       string  `json:"url"`
		ExpiresAt *string `json:"expires_at"`
		SHA256    string  `json:"sha256"`
	} `json:"share"`
	Ended *struct {
		Reason string `json:"reason"`
	} `json:"ended"`
}

func decodeStatus(t *testing.T, got response) realStatus {
	t.Helper()
	var status realStatus
	if err := json.Unmarshal([]byte(got.body), &status); err != nil {
		t.Fatalf("decode %q: %v", got.body, err)
	}
	return status
}

func publicGet(t *testing.T, link string) (int, http.Header, string) {
	t.Helper()
	res, err := http.Get(link)
	if err != nil {
		t.Fatal(err)
	}
	defer res.Body.Close()
	body, _ := io.ReadAll(res.Body)
	return res.StatusCode, res.Header, string(body)
}

func TestRealShareWorkerLifecycle(t *testing.T) {
	client := realShareClient(t)
	// A fresh file per run: its ref (the path's hash) has no link yet.
	dir := t.TempDir()
	page := filepath.Join(dir, "report-"+time.Now().Format("150405.000000")+".html")
	html := "<!doctype html><meta charset=utf-8><title>Synthetic</title><p id=x>Résumé</p><script>document.getElementById('x').dataset.ran='1'</script>"
	if err := os.WriteFile(page, []byte(html), 0o600); err != nil {
		t.Fatal(err)
	}
	engine := &fakeEngine{resolve: func(_, path string) (ResolvedArtifact, error) {
		if path != "report.html" {
			return ResolvedArtifact{}, &EngineError{Code: CodeArtifactNotFound, Message: "Artifact not found"}
		}
		return ResolvedArtifact{Path: page, Mime: "text/html", Filename: "report.html"}, nil
	}}
	ts := newTestServer(t, engine, func(cfg *Config) { cfg.Shares = client })
	base := "/api/threads/telegram-1/artifacts/share"
	q := "?path=report.html"

	none := decodeStatus(t, ts.get(base+q))
	if none.Share != nil || none.Ended != nil {
		t.Fatalf("fresh file has a link: %+v", none)
	}

	created := ts.post(base+"/create"+q, `{"expires":"7d","sha256":"`+digest(html)+`"}`)
	expect(t, created, http.StatusCreated, "")
	first := decodeStatus(t, created)
	if first.Share == nil || first.Share.ExpiresAt == nil || first.Share.SHA256 != digest(html) {
		t.Fatalf("created %+v", first)
	}
	link := first.Share.URL
	if !strings.HasPrefix(link, client.Origin()+"/s/") {
		t.Fatalf("link %q", link)
	}
	if again := decodeStatus(t, ts.get(base+q)); again.Share == nil || again.Share.URL != link {
		t.Fatalf("reopen shows %+v", again)
	}

	status, header, body := publicGet(t, link)
	if status != http.StatusOK || body != html {
		t.Fatalf("public page %d %q", status, body)
	}
	for name, want := range map[string]string{
		"Content-Type":            "text/html; charset=utf-8",
		"Cache-Control":           "no-store, max-age=0",
		"Referrer-Policy":         "no-referrer",
		"Content-Security-Policy": "sandbox allow-scripts allow-forms allow-popups allow-popups-to-escape-sandbox allow-modals allow-downloads; frame-ancestors 'none'",
	} {
		if got := header.Get(name); got != want {
			t.Errorf("%s = %q, want %q", name, got, want)
		}
	}
	if !strings.Contains(header.Get("X-Robots-Tag"), "noindex") || header.Get("Set-Cookie") != "" {
		t.Errorf("headers %v", header)
	}

	// One link per file, even across two gateways (the Worker decides).
	other := newTestServer(t, engine, func(cfg *Config) { cfg.Shares = client })
	expect(t, other.post(base+"/create"+q, `{"expires":"24h","sha256":"`+digest(html)+`"}`), http.StatusConflict, "This file already has an active link.")

	named := func(fields string) string { return `{` + fields + `"url":"` + link + `"}` }
	never := decodeStatus(t, ts.post(base+"/expiry"+q, named(`"expires":"never",`)))
	if never.Share == nil || never.Share.ExpiresAt != nil || never.Share.URL != link {
		t.Fatalf("never %+v", never)
	}

	revoked := decodeStatus(t, ts.post(base+"/revoke"+q, named("")))
	if revoked.Share != nil || revoked.Ended == nil || revoked.Ended.Reason != "revoked" {
		t.Fatalf("revoked %+v", revoked)
	}
	if status, _, body := publicGet(t, link); status != http.StatusNotFound || strings.Contains(body, "Résumé") {
		t.Fatalf("revoked link still serves: %d", status)
	}
	expect(t, ts.post(base+"/expiry"+q, named(`"expires":"7d",`)), http.StatusConflict, "This link is no longer active.")
	// Revoking again is answered with the state, not an error.
	expect(t, ts.post(base+"/revoke"+q, named("")), http.StatusOK, "")

	// The file changed on disk: a create naming the old version publishes nothing.
	changed := html + "<p>v2</p>"
	if err := os.WriteFile(page, []byte(changed), 0o600); err != nil {
		t.Fatal(err)
	}
	expect(t, ts.post(base+"/create"+q, `{"expires":"7d","sha256":"`+digest(html)+`"}`), http.StatusPreconditionFailed, "")
	if after := decodeStatus(t, ts.get(base+q)); after.Share != nil {
		t.Fatalf("a stale create published: %+v", after)
	}

	fresh := decodeStatus(t, ts.post(base+"/create"+q, `{"expires":"30d","sha256":"`+digest(changed)+`"}`))
	if fresh.Share == nil || fresh.Share.URL == link {
		t.Fatalf("a new link must have a new address: %+v", fresh)
	}
	if status, _, body := publicGet(t, fresh.Share.URL); status != http.StatusOK || body != changed {
		t.Fatalf("new link %d", status)
	}
	if status, _, _ := publicGet(t, link); status != http.StatusNotFound {
		t.Fatal("the revoked address came back")
	}
	// A device still showing the first link cannot change the new one.
	expect(t, ts.post(base+"/expiry"+q, named(`"expires":"never",`)), http.StatusConflict, "This link was replaced by a newer one.")
	expect(t, ts.post(base+"/revoke"+q, named("")), http.StatusConflict, "This link was replaced by a newer one.")
	if still := decodeStatus(t, ts.get(base+q)); still.Share == nil || still.Share.URL != fresh.Share.URL {
		t.Fatalf("the new link changed: %+v", still)
	}
	expect(t, ts.post(base+"/revoke"+q, `{"url":"`+fresh.Share.URL+`"}`), http.StatusOK, "")
}

// Concurrent creates through separate gateways for one file: one link.
func TestRealShareWorkerConcurrentCreates(t *testing.T) {
	client := realShareClient(t)
	page := filepath.Join(t.TempDir(), "race-"+time.Now().Format("150405.000000")+".html")
	html := "<p>race</p>"
	if err := os.WriteFile(page, []byte(html), 0o600); err != nil {
		t.Fatal(err)
	}
	engine := &fakeEngine{resolve: func(string, string) (ResolvedArtifact, error) {
		return ResolvedArtifact{Path: page, Mime: "text/html", Filename: "race.html"}, nil
	}}
	var servers []*testServer
	for range 5 {
		servers = append(servers, newTestServer(t, engine, func(cfg *Config) { cfg.Shares = client }))
	}
	// Twice: over a file never shared, then over its revoked link.
	for round := range 2 {
		codes := make([]int, len(servers))
		var wg sync.WaitGroup
		for i, srv := range servers {
			wg.Add(1)
			go func() {
				defer wg.Done()
				codes[i] = srv.post("/api/threads/telegram-1/artifacts/share/create?path=race.html", `{"expires":"24h","sha256":"`+digest(html)+`"}`).status
			}()
		}
		wg.Wait()
		created := 0
		for _, code := range codes {
			switch code {
			case http.StatusCreated:
				created++
			case http.StatusConflict:
			default:
				t.Fatalf("round %d codes %v", round, codes)
			}
		}
		if created != 1 {
			t.Fatalf("round %d: %d creates won: %v", round, created, codes)
		}
		status, err := client.Status(context.Background(), share.Ref(page))
		if err != nil || status.Link == nil {
			t.Fatalf("status %+v %v", status, err)
		}
		if _, err := client.Revoke(context.Background(), share.Ref(page), status.Link.URL); err != nil {
			t.Fatal(err)
		}
	}
}

// Update shared version against the real Worker: the same address and
// expiry show the version on screen only after the update; a file that
// changed again, a stale tab, and an ended link publish nothing.
func TestRealShareWorkerUpdate(t *testing.T) {
	client := realShareClient(t)
	page := filepath.Join(t.TempDir(), "revised-"+time.Now().Format("150405.000000")+".html")
	write := func(html string) {
		t.Helper()
		if err := os.WriteFile(page, []byte(html), 0o600); err != nil {
			t.Fatal(err)
		}
	}
	v1, v2, v3, v4 := "<p>first</p>", "<p>second</p>", "<p>third</p>", "<p>fourth</p>"
	write(v1)
	engine := &fakeEngine{resolve: func(string, string) (ResolvedArtifact, error) {
		return ResolvedArtifact{Path: page, Mime: "text/html", Filename: "revised.html"}, nil
	}}
	ts := newTestServer(t, engine, func(cfg *Config) { cfg.Shares = client })
	base := "/api/threads/telegram-1/artifacts/share"
	q := "?path=revised.html"
	created := decodeStatus(t, ts.post(base+"/create"+q, `{"expires":"7d","sha256":"`+digest(v1)+`"}`))
	link := created.Share.URL
	if never := decodeStatus(t, ts.post(base+"/expiry"+q, `{"expires":"never","url":"`+link+`"}`)); never.Share == nil || never.Share.ExpiresAt != nil {
		t.Fatalf("never %+v", never)
	}
	body := func(onScreen, linkShows string) string {
		return `{"url":"` + link + `","sha256":"` + digest(onScreen) + `","replaces":"` + digest(linkShows) + `"}`
	}
	shows := func(want string) {
		t.Helper()
		if status, _, got := publicGet(t, link); status != http.StatusOK || got != want {
			t.Fatalf("link shows %d %q, want %q", status, got, want)
		}
	}

	// The file was revised in place to v2 and the preview updated to it, but
	// the file changed again to v3 before the user confirmed.
	write(v3)
	expect(t, ts.post(base+"/update"+q, body(v2, v1)), http.StatusPreconditionFailed, "")
	shows(v1)
	write(v2)
	updated := decodeStatus(t, ts.post(base+"/update"+q, body(v2, v1)))
	if updated.Share == nil || updated.Share.URL != link || updated.Share.ExpiresAt != nil || updated.Share.SHA256 != digest(v2) {
		t.Fatalf("updated %+v", updated)
	}
	shows(v2)

	// A tab that still thinks the link shows v1 publishes nothing.
	write(v3)
	expect(t, ts.post(base+"/update"+q, body(v3, v1)), http.StatusConflict,
		"The link now shows another version, maybe updated from another device. Nothing was changed. Check the link, then update again if you still want to.")
	shows(v2)
	expect(t, ts.post(base+"/update"+q, body(v3, v2)), http.StatusOK, "")
	shows(v3)

	// Several gateways update to the same version at once: all end on it.
	write(v4)
	var wg sync.WaitGroup
	codes := make([]int, 5)
	for i := range codes {
		srv := newTestServer(t, engine, func(cfg *Config) { cfg.Shares = client })
		wg.Add(1)
		go func() {
			defer wg.Done()
			codes[i] = srv.post(base+"/update"+q, body(v4, v3)).status
		}()
	}
	wg.Wait()
	for _, code := range codes {
		if code != http.StatusOK {
			t.Fatalf("codes %v", codes)
		}
	}
	shows(v4)
	if now := decodeStatus(t, ts.get(base+q)); now.Share == nil || now.Share.URL != link || now.Share.ExpiresAt != nil {
		t.Fatalf("after updates %+v", now)
	}

	expect(t, ts.post(base+"/revoke"+q, `{"url":"`+link+`"}`), http.StatusOK, "")
	write(v1)
	expect(t, ts.post(base+"/update"+q, body(v1, v4)), http.StatusConflict, "This link is no longer active.")
	if status, _, _ := publicGet(t, link); status != http.StatusNotFound {
		t.Fatal("an update brought a revoked link back")
	}
}
