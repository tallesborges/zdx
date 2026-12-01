package miniapp

import (
	"context"
	"crypto/hmac"
	"crypto/sha256"
	"encoding/base64"
	"encoding/hex"
	"encoding/json"
	"net/http"
	"net/url"
	"sort"
	"strconv"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/tallesborges/zdx/apps/shared/protocol"
)

type fakeSecrets struct {
	mu      sync.Mutex
	created time.Time
	pending map[string]bool
	answers []SecretAnswer
}

func (f *fakeSecrets) SecretView(_ context.Context, id string) (json.RawMessage, error) {
	f.mu.Lock()
	defer f.mu.Unlock()
	if !f.pending[id] {
		return nil, &EngineError{Code: CodeNotFound, Message: "this secret request is no longer waiting"}
	}
	return json.Marshal(protocol.SecretDescriptor{ID: id, Origin: "https://a.example", CreatedAt: f.created.Unix(), ExpiresAt: f.created.Add(5 * time.Minute).Unix()})
}

func (f *fakeSecrets) SecretAnswer(_ context.Context, req SecretAnswer) error {
	f.mu.Lock()
	defer f.mu.Unlock()
	if !f.pending[req.ID] {
		return &EngineError{Code: CodeNotFound, Message: "this secret request is no longer waiting"}
	}
	delete(f.pending, req.ID)
	f.answers = append(f.answers, req)
	return nil
}

// signedInitData is freshInitData with extra signed fields.
func signedInitData(userID int64, authDate time.Time, extra map[string]string) string {
	fields := map[string]string{"auth_date": strconv.FormatInt(authDate.Unix(), 10), "user": `{"id":` + strconv.FormatInt(userID, 10) + `}`}
	for k, v := range extra {
		fields[k] = v
	}
	keys := make([]string, 0, len(fields))
	for k := range fields {
		keys = append(keys, k)
	}
	sort.Strings(keys)
	lines := make([]string, len(keys))
	for i, k := range keys {
		lines[i] = k + "=" + fields[k]
	}
	secret := hmac.New(sha256.New, []byte("WebAppData"))
	secret.Write([]byte(testBotToken))
	mac := hmac.New(sha256.New, secret.Sum(nil))
	mac.Write([]byte(strings.Join(lines, "\n")))
	values := url.Values{}
	for k, v := range fields {
		values.Set(k, v)
	}
	values.Set("hash", hex.EncodeToString(mac.Sum(nil)))
	return values.Encode()
}

func sealedBody(t *testing.T) string {
	t.Helper()
	key := make([]byte, 65)
	key[0] = 4
	enc := base64.RawURLEncoding.EncodeToString
	data, _ := json.Marshal(map[string]any{"sealed": map[string]string{"public_key": enc(key), "iv": enc(make([]byte, 12)), "ciphertext": enc(make([]byte, 32))}})
	return string(data)
}

func TestSecretRoutesNeedTheRequestsOwnFreshLink(t *testing.T) {
	t.Parallel()
	now := time.Now()
	id, other := "s_AAAAAAAAAAAAAAAAAAAAAA", "s_BBBBBBBBBBBBBBBBBBBBBB"
	secrets := &fakeSecrets{created: now, pending: map[string]bool{id: true, other: true}}
	ts := newTestServer(t, &fakeEngine{}, func(c *Config) { c.Secrets = secrets })
	auth := func(start string, at time.Time) map[string]string {
		return map[string]string{"Authorization": "tma " + signedInitData(testUserID, at, map[string]string{"start_param": start})}
	}

	got := ts.do(http.MethodGet, "/api/secrets/"+id, nil, auth(id, now))
	expect(t, got, http.StatusOK, "")
	if !strings.Contains(got.body, `"origin":"https://a.example"`) || got.header.Get("Cache-Control") != "no-store" {
		t.Fatalf("view: %d %s %v", got.status, got.body, got.header)
	}
	expect(t, ts.do(http.MethodGet, "/api/secrets/"+id, nil, auth(other, now)), http.StatusForbidden,
		"This form belongs to another secret request. Open it from its Telegram message.")
	expect(t, ts.do(http.MethodGet, "/api/secrets/"+id, nil, map[string]string{"Authorization": "tma " + freshInitData(testUserID, now)}), http.StatusForbidden,
		"This form belongs to another secret request. Open it from its Telegram message.")
	expect(t, ts.do(http.MethodGet, "/api/secrets/"+id, nil, auth(id, now.Add(-10*time.Minute))), http.StatusForbidden,
		"This form was opened before the request. Open it again from its Telegram message.")
	expect(t, ts.do(http.MethodGet, "/api/secrets/nope", nil, auth("nope", now)), http.StatusBadRequest, "Invalid secret request id")
	expect(t, ts.do(http.MethodGet, "/api/secrets/"+id, nil, map[string]string{"Authorization": "tma " + signedInitData(999, now, map[string]string{"start_param": id})}), http.StatusForbidden, "Telegram user is not allowed")

	post := func(start, body string) response {
		return ts.do(http.MethodPost, "/api/secrets/"+id+"/answer", strings.NewReader(body), auth(start, now))
	}
	expect(t, post(other, sealedBody(t)), http.StatusForbidden, "This form belongs to another secret request. Open it from its Telegram message.")
	expect(t, post(id, `{"sealed":{"public_key":"x","iv":"y","ciphertext":"z"}}`), http.StatusBadRequest, "Invalid answer: sealed public_key must be an uncompressed P-256 key in base64url")
	expect(t, post(id, `{"sealed":{},"value":"plain"}`), http.StatusBadRequest, "The answer is not valid JSON")
	expect(t, post(id, `{"sealed":{"ciphertext":"`+strings.Repeat("A", secretBodyLimit)+`"}}`), http.StatusRequestEntityTooLarge, "The answer is too large")
	expect(t, post(id, sealedBody(t)), http.StatusOK, `{"status":"answered"}`)
	expect(t, post(id, sealedBody(t)), http.StatusNotFound, "this secret request is no longer waiting")

	got = ts.do(http.MethodPost, "/api/secrets/"+other+"/answer", strings.NewReader(`{"deny":true}`), auth(other, now))
	expect(t, got, http.StatusOK, `{"status":"denied"}`)
	secrets.mu.Lock()
	defer secrets.mu.Unlock()
	if len(secrets.answers) != 2 || secrets.answers[0].UserID != testUserID || secrets.answers[0].Sealed == nil || !secrets.answers[1].Deny || secrets.answers[1].Sealed != nil {
		t.Fatalf("answers: %+v", secrets.answers)
	}
}

func TestSecretRoutesWithoutARelayAre503(t *testing.T) {
	t.Parallel()
	ts := newTestServer(t, &fakeEngine{})
	id := "s_AAAAAAAAAAAAAAAAAAAAAA"
	got := ts.do(http.MethodGet, "/api/secrets/"+id, nil, map[string]string{"Authorization": "tma " + signedInitData(testUserID, time.Now(), map[string]string{"start_param": id})})
	expect(t, got, http.StatusServiceUnavailable, "The secret relay is not available on this server yet")
}
