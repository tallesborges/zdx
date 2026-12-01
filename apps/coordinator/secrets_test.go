//go:build unix

package coordinator

import (
	"bufio"
	"context"
	"crypto/ecdh"
	"crypto/rand"
	"encoding/base64"
	"encoding/json"
	"net"
	"strings"
	"testing"
	"time"

	"github.com/tallesborges/zdx/apps/shared/protocol"
)

// secretServer is a Server with the maps Serve makes, no runner: the
// secret relay never starts one.
func secretServer() *Server {
	return &Server{
		threads: map[string]*threadState{}, subs: map[*subscriber]struct{}{}, changed: make(chan struct{}),
		workers: workerState{byID: map[string]*worker{}, updating: map[string]int{}},
	}
}

type secretConn struct {
	t    *testing.T
	conn net.Conn
	r    *bufio.Reader
}

func openSecret(t *testing.T, s *Server, ctx context.Context, line string) *secretConn {
	t.Helper()
	client, server := net.Pipe()
	go s.handle(ctx, server)
	t.Cleanup(func() { client.Close() })
	c := &secretConn{t: t, conn: client, r: bufio.NewReader(client)}
	c.send(line)
	return c
}

func (c *secretConn) send(line string) {
	c.t.Helper()
	_ = c.conn.SetWriteDeadline(time.Now().Add(5 * time.Second))
	if _, err := c.conn.Write([]byte(line + "\n")); err != nil {
		c.t.Fatal(err)
	}
}

func (c *secretConn) next() map[string]any {
	c.t.Helper()
	_ = c.conn.SetReadDeadline(time.Now().Add(5 * time.Second))
	line, err := c.r.ReadBytes('\n')
	if err != nil {
		c.t.Fatalf("read: %v", err)
	}
	var m map[string]any
	if err := json.Unmarshal(line, &m); err != nil {
		c.t.Fatalf("decode %q: %v", line, err)
	}
	return m
}

func call(t *testing.T, s *Server, line string) map[string]any {
	t.Helper()
	return openSecret(t, s, context.Background(), line).next()
}

func secretKey(t *testing.T) string {
	t.Helper()
	k, err := ecdh.P256().GenerateKey(rand.Reader)
	if err != nil {
		t.Fatal(err)
	}
	return base64.RawURLEncoding.EncodeToString(k.PublicKey().Bytes())
}

func secretRequestLine(t *testing.T, thread string, ttl int) string {
	t.Helper()
	req := protocol.SecretRequest{
		ThreadID: thread, Origin: "https://login.example.com", URL: "https://login.example.com/signin", Title: "Sign in",
		Fields:    []protocol.SecretField{{ID: "f1", Kind: "password", Label: "Password", InputType: "password", FrameOrigin: "https://login.example.com"}},
		PublicKey: secretKey(t), TTLSecs: ttl,
	}
	line, err := protocol.EncodeLine(protocol.OpSecretRequest, req)
	if err != nil {
		t.Fatal(err)
	}
	return string(line)
}

func rendererSub(s *Server) *subscriber {
	sub := &subscriber{renderer: true, out: make(chan []byte, 64), done: make(chan struct{})}
	s.mu.Lock()
	s.subs[sub] = struct{}{}
	s.mu.Unlock()
	return sub
}

func nextEvent(t *testing.T, sub *subscriber) map[string]any {
	t.Helper()
	select {
	case data := <-sub.out:
		var m struct {
			Event map[string]any `json:"event"`
		}
		if err := json.Unmarshal(data, &m); err != nil {
			t.Fatal(err)
		}
		return m.Event
	case <-time.After(5 * time.Second):
		t.Fatal("no event")
		return nil
	}
}

func sealedLine(t *testing.T, id string) string {
	t.Helper()
	b := func(n int) string { return base64.RawURLEncoding.EncodeToString(make([]byte, n)) }
	key, _ := base64.RawURLEncoding.DecodeString(secretKey(t))
	return `{"op":"secret_answer","id":"` + id + `","user_id":7,"sealed":{"public_key":"` + base64.RawURLEncoding.EncodeToString(key) + `","iv":"` + b(12) + `","ciphertext":"` + b(40) + `"}}`
}

func TestSecretRelayHandsTheSealedAnswerToTheHelperOnce(t *testing.T) {
	t.Parallel()
	s := secretServer()
	topic := int64(9)
	s.threads["telegram-1-topic-9"] = &threadState{route: &Route{Chat: 1, Topic: &topic}}
	s.workers.byID["worker-a"] = &worker{id: "worker-a", owner: "telegram-1-topic-9"}
	renderer := rendererSub(s)

	helper := openSecret(t, s, context.Background(), secretRequestLine(t, "worker-a", 120))
	pending := helper.next()
	id, _ := pending["id"].(string)
	if pending["reply"] != "secret_pending" || !protocol.ValidSecretID(id) {
		t.Fatalf("pending: %v", pending)
	}
	ev := nextEvent(t, renderer)
	secret, _ := ev["secret"].(map[string]any)
	if ev["type"] != "secret_requested" || ev["thread_id"] != "telegram-1-topic-9" || secret["id"] != id || secret["thread_id"] != "worker-a" || secret["origin"] != "https://login.example.com" {
		t.Fatalf("requested event: %v", ev)
	}
	if route, _ := ev["route"].(map[string]any); route["chat"] != float64(1) || route["topic"] != float64(9) {
		t.Fatalf("route: %v", ev["route"])
	}

	view := call(t, s, `{"op":"secret_view","id":"`+id+`"}`)
	if view["reply"] != "secret" || view["secret"].(map[string]any)["public_key"] == "" {
		t.Fatalf("view: %v", view)
	}
	if got := call(t, s, sealedLine(t, id)); got["reply"] != "ok" {
		t.Fatalf("answer: %v", got)
	}
	answer := helper.next()
	if answer["reply"] != "secret_answer" || answer["sealed"].(map[string]any)["iv"] == "" {
		t.Fatalf("helper answer: %v", answer)
	}
	if got := call(t, s, sealedLine(t, id)); got["code"] != "not_found" {
		t.Fatalf("second answer: %v", got)
	}
	if got := call(t, s, `{"op":"secret_view","id":"`+id+`"}`); got["code"] != "not_found" {
		t.Fatalf("view after answer: %v", got)
	}
	helper.send(`{"result":"filled"}`)
	settled := nextEvent(t, renderer)
	out, _ := settled["secret"].(map[string]any)
	if settled["type"] != "secret_settled" || out["outcome"] != "filled" || out["id"] != id {
		t.Fatalf("settled: %v", settled)
	}
	data, _ := json.Marshal(settled)
	if strings.Contains(string(data), "ciphertext") {
		t.Fatalf("settled event carries the answer: %s", data)
	}
}

func TestSecretRelayDenialExpiryAndCancel(t *testing.T) {
	t.Parallel()
	s := secretServer()
	renderer := rendererSub(s)

	denied := openSecret(t, s, context.Background(), secretRequestLine(t, "thread-d", 120))
	id := denied.next()["id"].(string)
	nextEvent(t, renderer)
	if got := call(t, s, `{"op":"secret_answer","id":"`+id+`","user_id":7,"deny":true}`); got["reply"] != "ok" {
		t.Fatalf("deny: %v", got)
	}
	if got := denied.next(); got["reply"] != "secret_denied" {
		t.Fatalf("denied helper: %v", got)
	}
	if ev := nextEvent(t, renderer); ev["secret"].(map[string]any)["outcome"] != "denied" {
		t.Fatalf("denied event: %v", ev)
	}

	// One pending request per thread.
	first := openSecret(t, s, context.Background(), secretRequestLine(t, "thread-c", 120))
	id = first.next()["id"].(string)
	nextEvent(t, renderer)
	if got := call(t, s, secretRequestLine(t, "thread-c", 120)); got["code"] != "busy" {
		t.Fatalf("second request: %v", got)
	}
	first.conn.Close()
	if ev := nextEvent(t, renderer); ev["secret"].(map[string]any)["outcome"] != "cancelled" {
		t.Fatalf("cancel event: %v", ev)
	}
	if got := call(t, s, `{"op":"secret_view","id":"`+id+`"}`); got["code"] != "not_found" {
		t.Fatalf("view after cancel: %v", got)
	}

	ctx, cancel := context.WithCancel(context.Background())
	stopping := openSecret(t, s, ctx, secretRequestLine(t, "thread-s", 120))
	stopping.next()
	nextEvent(t, renderer)
	cancel()
	if got := stopping.next(); got["code"] != "cancelled" {
		t.Fatalf("stopping: %v", got)
	}
}

func TestSecretRelayExpires(t *testing.T) {
	t.Parallel()
	s := secretServer()
	helper := openSecret(t, s, context.Background(), secretRequestLine(t, "thread-e", 30))
	id := helper.next()["id"].(string)
	s.mu.Lock()
	p := s.secrets.pending[id]
	p.desc.ExpiresAt = time.Now().Unix()
	s.mu.Unlock()
	if got := call(t, s, sealedLine(t, id)); got["code"] != "not_found" {
		t.Fatalf("answer after expiry: %v", got)
	}
}

func TestSecretRelayRefusesBadRequests(t *testing.T) {
	t.Parallel()
	s := secretServer()
	base := protocol.SecretRequest{
		ThreadID: "thread-1", Origin: "https://a.example", URL: "https://a.example/login", Title: "x",
		Fields:    []protocol.SecretField{{ID: "f1", Kind: "password", Label: "P", InputType: "password", FrameOrigin: "https://a.example"}},
		PublicKey: secretKey(t), TTLSecs: 60,
	}
	cases := map[string]func(r *protocol.SecretRequest){
		"plain http":       func(r *protocol.SecretRequest) { r.Origin, r.URL = "http://a.example", "http://a.example/login" },
		"url query":        func(r *protocol.SecretRequest) { r.URL = "https://a.example/login?token=1" },
		"url other origin": func(r *protocol.SecretRequest) { r.URL = "https://b.example/login" },
		"unknown kind":     func(r *protocol.SecretRequest) { r.Fields[0].Kind = "email" },
		"frame origin":     func(r *protocol.SecretRequest) { r.Fields[0].FrameOrigin = "data:" },
		"no fields":        func(r *protocol.SecretRequest) { r.Fields = nil },
		"bad key":          func(r *protocol.SecretRequest) { r.PublicKey = "AAAA" },
		"long ttl":         func(r *protocol.SecretRequest) { r.TTLSecs = 3600 },
		"control chars":    func(r *protocol.SecretRequest) { r.Note = "a\nb" },
		"bad thread":       func(r *protocol.SecretRequest) { r.ThreadID = "../x" },
	}
	for name, mutate := range cases {
		req := base
		req.Fields = append([]protocol.SecretField(nil), base.Fields...)
		mutate(&req)
		line, _ := protocol.EncodeLine(protocol.OpSecretRequest, req)
		if got := call(t, s, string(line)); got["code"] != "invalid" {
			t.Errorf("%s: %v", name, got)
		}
	}
	if got := call(t, s, `{"op":"secret_answer","id":"s_AAAAAAAAAAAAAAAAAAAAAA","user_id":7,"sealed":{"public_key":"x","iv":"y","ciphertext":"z"}}`); got["code"] != "invalid" {
		t.Errorf("bad sealed: %v", got)
	}
	if got := call(t, s, `{"op":"secret_view","id":"nope"}`); got["code"] != "invalid" {
		t.Errorf("bad id: %v", got)
	}
}
