package share

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"io"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
	"time"
)

const testToken = "test-admin-token-0123456789abcdefghijkl"

func TestNewChecksTheOriginAndToken(t *testing.T) {
	t.Parallel()
	for _, base := range []string{"https://share.example.test", "https://share.example.test/", "http://127.0.0.1:8787", "http://localhost:8787", "http://[::1]:8787"} {
		if _, err := New(base, testToken); err != nil {
			t.Errorf("New(%q): %v", base, err)
		}
	}
	for _, base := range []string{"", "share.example.test", "http://share.example.test", "ftp://share.example.test", "https://share.example.test/api", "https://user:pw@share.example.test", "https://share.example.test?x=1"} {
		if _, err := New(base, testToken); err == nil {
			t.Errorf("New(%q) accepted", base)
		}
	}
	if _, err := New("https://share.example.test", "short"); err == nil {
		t.Error("short token accepted")
	}
}

func TestRefIsAStableHashOfThePath(t *testing.T) {
	t.Parallel()
	ref := Ref("/home/user/report.html")
	if len(ref) != 64 || strings.Contains(ref, "report") {
		t.Fatalf("ref %q", ref)
	}
	if Ref("/home/user/report.html") != ref || Ref("/home/user/other.html") == ref {
		t.Fatal("ref is not a stable per-path id")
	}
}

type recorded struct {
	method, path, query, auth, contentType, digest, linkID string
	body                                                   []byte
}

func fakeWorker(t *testing.T, answer func(r recorded) (int, any)) (*Client, *[]recorded, *httptest.Server) {
	t.Helper()
	var calls []recorded
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		body, _ := io.ReadAll(r.Body)
		rec := recorded{r.Method, r.URL.Path, r.URL.RawQuery, r.Header.Get("Authorization"), r.Header.Get("Content-Type"), r.Header.Get("X-Zdx-Sha256"), r.Header.Get("X-Zdx-Link-Id"), body}
		calls = append(calls, rec)
		status, out := answer(rec)
		w.Header().Set("Content-Type", "application/json")
		w.WriteHeader(status)
		if s, ok := out.(string); ok {
			_, _ = io.WriteString(w, s)
			return
		}
		_ = json.NewEncoder(w).Encode(out)
	}))
	t.Cleanup(srv.Close)
	client, err := New(srv.URL, testToken)
	if err != nil {
		t.Fatal(err)
	}
	return client, &calls, srv
}

func activeStatus(origin string) map[string]any {
	return map[string]any{
		"share": map[string]any{
			"url":        origin + "/s/" + strings.Repeat("A", 43),
			"created_at": "2026-12-16T10:00:00Z",
			"expires_at": "2026-12-23T10:00:00Z",
			"sha256":     strings.Repeat("a", 64),
			"size_bytes": 12,
		},
		"ended": nil,
	}
}

func TestCreateSendsTheSnapshotWithItsDigestAndExpiry(t *testing.T) {
	t.Parallel()
	var origin string
	client, calls, srv := fakeWorker(t, func(recorded) (int, any) { return http.StatusCreated, activeStatus(origin) })
	origin = srv.URL
	ref := Ref("/tmp/a.html")
	html := []byte("<p>hello</p>")
	status, err := client.Create(context.Background(), ref, html, "7d")
	if err != nil {
		t.Fatal(err)
	}
	if status.Link == nil || status.Link.ExpiresAt == nil || !status.Link.ExpiresAt.Equal(time.Date(2026, 12, 23, 10, 0, 0, 0, time.UTC)) {
		t.Fatalf("status %+v", status)
	}
	got := (*calls)[0]
	sum := sha256.Sum256(html)
	if got.method != http.MethodPost || got.path != "/api/v1/artifacts/"+ref+"/share" || got.query != "expires=7d" ||
		got.auth != "Bearer "+testToken || got.contentType != "text/html" || got.digest != hex.EncodeToString(sum[:]) || string(got.body) != string(html) {
		t.Fatalf("request %+v", got)
	}
	if _, err := client.Create(context.Background(), ref, html, "1y"); err == nil {
		t.Fatal("bad expiry sent")
	}
	if _, err := client.Status(context.Background(), "../../etc"); err == nil {
		t.Fatal("bad ref sent")
	}
	if len(*calls) != 1 {
		t.Fatalf("%d calls", len(*calls))
	}
}

// Changes name the link the user saw (the SHA-256 of its token), so they
// never land on a link that replaced it.
func TestExpiryAndRevokeNameTheLinkTheUserSaw(t *testing.T) {
	t.Parallel()
	var origin string
	client, calls, srv := fakeWorker(t, func(r recorded) (int, any) {
		if r.method == http.MethodPatch {
			return http.StatusOK, activeStatus(origin)
		}
		return http.StatusOK, map[string]any{"share": nil, "ended": map[string]any{"reason": "revoked", "at": "2026-12-16T10:00:00Z"}}
	})
	origin = srv.URL
	ref := Ref("/tmp/b.html")
	token := strings.Repeat("A", 43)
	link := origin + "/s/" + token
	if _, err := client.SetExpiry(context.Background(), ref, link, "never"); err != nil {
		t.Fatal(err)
	}
	status, err := client.Revoke(context.Background(), ref, link)
	if err != nil {
		t.Fatal(err)
	}
	if status.Link != nil || status.Ended == nil || status.Ended.Reason != "revoked" {
		t.Fatalf("status %+v", status)
	}
	sum := sha256.Sum256([]byte(token))
	id := hex.EncodeToString(sum[:])
	if (*calls)[0].method != http.MethodPatch || string((*calls)[0].body) != `{"expires":"never"}` || (*calls)[0].contentType != "application/json" || (*calls)[0].linkID != id {
		t.Fatalf("expiry call %+v", (*calls)[0])
	}
	if (*calls)[1].method != http.MethodDelete || (*calls)[1].linkID != id {
		t.Fatalf("revoke call %+v", (*calls)[1])
	}
	for _, foreign := range []string{"https://evil.example/s/" + token, origin + "/s/short", origin + "/x/" + token, ""} {
		if _, err := client.Revoke(context.Background(), ref, foreign); !errors.Is(err, ErrForeignLink) {
			t.Errorf("revoke %q: %v", foreign, err)
		}
	}
	if len(*calls) != 2 {
		t.Fatalf("%d calls", len(*calls))
	}
}

// A success that does not show the change is not believed, and an answer
// without both members is not read as "not shared".
func TestAnswersMustShowTheChange(t *testing.T) {
	t.Parallel()
	var origin string
	answer := any(nil)
	client, _, srv := fakeWorker(t, func(recorded) (int, any) { return http.StatusOK, answer })
	origin = srv.URL
	ref := Ref("/tmp/f.html")
	link := origin + "/s/" + strings.Repeat("A", 43)
	none := map[string]any{"share": nil, "ended": nil}

	answer = none
	if _, err := client.Create(context.Background(), ref, []byte("x"), "7d"); !errors.Is(err, ErrNoAnswer) {
		t.Errorf("create answered no link: %v", err)
	}
	if _, err := client.SetExpiry(context.Background(), ref, link, "7d"); !errors.Is(err, ErrNoAnswer) {
		t.Errorf("expiry answered no link: %v", err)
	}
	answer = activeStatus(origin)
	if _, err := client.Revoke(context.Background(), ref, link); !errors.Is(err, ErrNoAnswer) {
		t.Errorf("revoke answered an active link: %v", err)
	}
	for _, bad := range []any{"{}", "null", map[string]any{"share": nil}, map[string]any{"share": nil, "ended": map[string]any{"reason": "revoked"}}} {
		answer = bad
		if _, err := client.Status(context.Background(), ref); !errors.Is(err, ErrNoAnswer) {
			t.Errorf("status %v: %v", bad, err)
		}
	}
	answer = none
	if status, err := client.Status(context.Background(), ref); err != nil || status.Link != nil || status.Ended != nil {
		t.Errorf("never shared: %+v %v", status, err)
	}
}

func TestRefusalsCarryTheCodeAndCurrentState(t *testing.T) {
	t.Parallel()
	var origin string
	client, _, srv := fakeWorker(t, func(recorded) (int, any) {
		return http.StatusConflict, map[string]any{"error": "already_shared", "message": "x", "status": activeStatus(origin)}
	})
	origin = srv.URL
	_, err := client.Create(context.Background(), Ref("/tmp/c.html"), []byte("x"), "24h")
	var refused *Error
	if !errors.As(err, &refused) || refused.Code != CodeAlreadyShared || refused.HTTPStatus != http.StatusConflict || refused.Current == nil || refused.Current.Link == nil {
		t.Fatalf("err %#v", err)
	}
}

// A status naming a link outside the configured origin, or a malformed one,
// is never shown: it counts as no answer.
func TestRefusesLinksOutsideTheOrigin(t *testing.T) {
	t.Parallel()
	for name, body := range map[string]any{
		"foreign origin": activeStatus("https://evil.example"),
		"bad token":      map[string]any{"share": map[string]any{"url": "ORIGIN/s/short", "created_at": "2026-12-16T10:00:00Z", "sha256": strings.Repeat("a", 64)}},
		"both":           map[string]any{"share": activeStatus("ORIGIN")["share"], "ended": map[string]any{"reason": "revoked", "at": "2026-12-16T10:00:00Z"}},
		"reason":         map[string]any{"share": nil, "ended": map[string]any{"reason": "deleted", "at": "2026-12-16T10:00:00Z"}},
		"not json":       "<html>",
	} {
		t.Run(name, func(t *testing.T) {
			t.Parallel()
			var origin string
			client, _, srv := fakeWorker(t, func(recorded) (int, any) {
				encoded, _ := json.Marshal(body)
				if s, ok := body.(string); ok {
					return http.StatusOK, s
				}
				return http.StatusOK, strings.ReplaceAll(string(encoded), "ORIGIN", origin)
			})
			origin = srv.URL
			if _, err := client.Status(context.Background(), Ref("/tmp/d.html")); !errors.Is(err, ErrNoAnswer) {
				t.Fatalf("err %v", err)
			}
		})
	}
}

func TestTransportFailuresAreNoAnswerAndRedirectsAreNotFollowed(t *testing.T) {
	t.Parallel()
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		http.Redirect(w, r, "https://elsewhere.example/steal", http.StatusFound)
	}))
	t.Cleanup(srv.Close)
	client, err := New(srv.URL, testToken)
	if err != nil {
		t.Fatal(err)
	}
	var refused *Error
	if _, err := client.Status(context.Background(), Ref("/tmp/e.html")); !errors.As(err, &refused) || refused.HTTPStatus != http.StatusFound {
		t.Fatalf("redirect: %v", err)
	}
	srv.Close()
	if _, err := client.Status(context.Background(), Ref("/tmp/e.html")); !errors.Is(err, ErrNoAnswer) || strings.Contains(err.Error(), "/api/v1") {
		t.Fatalf("closed server: %v", err)
	}
}
