//go:build unix

package coordinator

import (
	"bufio"
	"context"
	"crypto/rand"
	"encoding/base64"
	"encoding/json"
	"net"
	"time"

	"github.com/tallesborges/zdx/apps/shared/protocol"
)

// Secret relay limits: one pending request per thread, a few in all.
const (
	secretMaxPending = 8
	// SecretResultWait bounds the helper's result line after the answer.
	SecretResultWait = 2 * time.Minute
)

// secretState is the relay's pending requests (s.mu). It holds no secret:
// only descriptors and, for an instant, the sealed answer on its way to the
// helper's connection.
type secretState struct {
	pending map[string]*pendingSecret
}

type pendingSecret struct {
	desc        protocol.SecretDescriptor
	routeThread string
	route       *Route
	answered    bool
	answer      chan protocol.SecretAnswer
}

// secretRequest serves the helper's secret_request connection (protocol
// secret.go): it holds the request until the user answers, denies, or it
// expires, hands the sealed answer to the helper, and sends the events the
// gateway turns into the Telegram prompt and its outcome.
func (s *Server) secretRequest(ctx context.Context, conn net.Conn, r *bufio.Reader, line []byte) {
	var req protocol.SecretRequest
	if err := json.Unmarshal(line, &req); err != nil {
		write(conn, errorReply("invalid", "decode secret_request: %v", err))
		return
	}
	if req.TTLSecs == 0 {
		req.TTLSecs = protocol.SecretDefaultTTL
	}
	if err := req.Validate(); err != nil {
		write(conn, errorReply("invalid", "secret_request: %v", err))
		return
	}
	if !validName(req.ThreadID) {
		write(conn, errorReply("invalid", "secret_request: invalid thread id %q", req.ThreadID))
		return
	}
	id, err := newSecretID()
	if err != nil {
		write(conn, errorReply("internal", "secret_request: %v", err))
		return
	}
	now := time.Now()
	p := &pendingSecret{
		desc: protocol.SecretDescriptor{
			ID: id, ThreadID: req.ThreadID, Origin: req.Origin, URL: req.URL, Title: req.Title, Fields: req.Fields,
			Note: req.Note, PublicKey: req.PublicKey, CreatedAt: now.Unix(), ExpiresAt: now.Add(time.Duration(req.TTLSecs) * time.Second).Unix(),
		},
		answer: make(chan protocol.SecretAnswer, 1),
	}
	s.mu.Lock()
	if s.secrets.pending == nil {
		s.secrets.pending = map[string]*pendingSecret{}
	}
	if len(s.secrets.pending) >= secretMaxPending {
		s.mu.Unlock()
		write(conn, errorReply("busy", "secret_request: %d requests already wait for the user", secretMaxPending))
		return
	}
	for _, other := range s.secrets.pending {
		if other.desc.ThreadID == req.ThreadID {
			s.mu.Unlock()
			write(conn, errorReply("busy", "secret_request: thread %s already waits for a secret (%s)", req.ThreadID, other.desc.ID))
			return
		}
	}
	// The prompt goes where the thread answers: a worker's owner topic.
	p.routeThread = req.ThreadID
	if w := s.workers.byID[req.ThreadID]; w != nil && w.owner != "" {
		p.routeThread = w.owner
	}
	if th := s.threads[p.routeThread]; th != nil {
		p.route = th.route
	}
	desc := p.desc
	s.secrets.pending[id] = p
	s.mu.Unlock()

	settle := func(outcome, detail string) {
		s.emit(p.routeThread, 0, 0, map[string]any{"type": protocol.EventSecretSettled, "thread_id": p.routeThread, "route": p.route,
			"secret": protocol.SecretSettled{ID: id, Origin: desc.Origin, Outcome: outcome, Detail: detail}})
	}
	drop := func() {
		s.mu.Lock()
		delete(s.secrets.pending, id)
		s.mu.Unlock()
	}
	if !write(conn, map[string]any{"reply": protocol.ReplySecretPending, "id": id, "expires_at": desc.ExpiresAt}) {
		drop()
		return
	}
	s.emit(p.routeThread, 0, 0, map[string]any{"type": protocol.EventSecretRequested, "thread_id": p.routeThread, "route": p.route, "secret": desc})

	// Any line or the end of the connection before the answer cancels the
	// request; after it, the one line is the helper's result.
	lines := make(chan []byte, 1)
	go func() {
		defer close(lines)
		for {
			l, err := readLine(r)
			if err != nil {
				return
			}
			lines <- l
		}
	}()
	timer := time.NewTimer(time.Until(time.Unix(desc.ExpiresAt, 0)))
	defer timer.Stop()
	var ans protocol.SecretAnswer
	select {
	case ans = <-p.answer:
	case <-lines:
		drop()
		settle(protocol.SecretCancelled, "the helper stopped waiting")
		return
	case <-timer.C:
		drop()
		write(conn, errorReply(protocol.SecretExpired, "the user did not answer before the request expired"))
		settle(protocol.SecretExpired, "")
		return
	case <-ctx.Done():
		drop()
		write(conn, errorReply(protocol.SecretCancelled, "the engine service is stopping"))
		settle(protocol.SecretCancelled, "the engine service stopped")
		return
	}
	drop()
	if ans.Deny {
		write(conn, map[string]any{"reply": protocol.ReplySecretDenied})
		settle(protocol.SecretDenied, "")
		return
	}
	if !write(conn, map[string]any{"reply": protocol.ReplySecretAnswer, "sealed": ans.Sealed}) {
		settle(protocol.SecretFailed, "the helper went away before the answer reached it")
		return
	}
	ans.Sealed = nil
	wait := time.NewTimer(SecretResultWait)
	defer wait.Stop()
	select {
	case l, ok := <-lines:
		var res protocol.SecretResult
		if !ok || json.Unmarshal(l, &res) != nil || (res.Result != protocol.SecretFilled && res.Result != protocol.SecretFailed) {
			settle(protocol.SecretFailed, "the helper ended without a result")
			return
		}
		detail := res.Detail
		if len(detail) > 200 {
			detail = detail[:200]
		}
		settle(res.Result, detail)
	case <-wait.C:
		settle(protocol.SecretFailed, "the helper sent no result")
	case <-ctx.Done():
		settle(protocol.SecretFailed, "the engine service stopped")
	}
}

// secretView answers secret_view: the descriptor of a pending request.
func (s *Server) secretView(conn net.Conn, line []byte) {
	var req protocol.SecretView
	if err := json.Unmarshal(line, &req); err != nil || !protocol.ValidSecretID(req.ID) {
		write(conn, errorReply("invalid", "secret_view needs a request id"))
		return
	}
	s.mu.Lock()
	p := s.secrets.pending[req.ID]
	var desc protocol.SecretDescriptor
	answered := false
	if p != nil {
		desc, answered = p.desc, p.answered
	}
	s.mu.Unlock()
	if p == nil || answered || time.Now().Unix() >= desc.ExpiresAt {
		write(conn, errorReply("not_found", "this secret request is no longer waiting"))
		return
	}
	write(conn, map[string]any{"reply": protocol.ReplySecret, "secret": desc})
}

// secretAnswer answers secret_answer: the sealed values (or a denial) go
// to the waiting helper once; nothing is kept.
func (s *Server) secretAnswer(conn net.Conn, line []byte) {
	var req protocol.SecretAnswer
	if err := json.Unmarshal(line, &req); err != nil || !protocol.ValidSecretID(req.ID) {
		write(conn, errorReply("invalid", "secret_answer needs a request id"))
		return
	}
	if !req.Deny {
		if err := req.Sealed.Validate(); err != nil {
			write(conn, errorReply("invalid", "secret_answer: %v", err))
			return
		}
	}
	s.mu.Lock()
	p := s.secrets.pending[req.ID]
	switch {
	case p == nil || time.Now().Unix() >= p.desc.ExpiresAt:
		s.mu.Unlock()
		write(conn, errorReply("not_found", "this secret request is no longer waiting"))
		return
	case p.answered:
		s.mu.Unlock()
		write(conn, errorReply("conflict", "this secret request was already answered"))
		return
	}
	p.answered = true
	p.answer <- req
	s.mu.Unlock()
	write(conn, map[string]any{"reply": "ok"})
}

func newSecretID() (string, error) {
	var b [16]byte
	if _, err := rand.Read(b[:]); err != nil {
		return "", err
	}
	return "s_" + base64.RawURLEncoding.EncodeToString(b[:]), nil
}
