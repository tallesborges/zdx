package miniapp

import (
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"io"
	"net/http"
	"os"
	"path/filepath"
	"regexp"
	"strconv"
	"strings"
	"syscall"
	"unicode"

	"github.com/tallesborges/zdx/apps/gateway/internal/conversation"
	"github.com/tallesborges/zdx/apps/gateway/internal/share"
)

// Shares is the share Worker's admin API ([share.Client]). The Worker holds
// every link's state; the routes add the Mini App's authorization, the
// artifact resolution, and the snapshot read.
type Shares interface {
	Status(ctx context.Context, ref string) (share.Status, error)
	Create(ctx context.Context, ref string, html []byte, expires string) (share.Status, error)
	// Update replaces the snapshot of link with html; replaces is the
	// snapshot the user saw that link show ([share.CodeVersionChanged] when it
	// shows another one now).
	Update(ctx context.Context, ref, link, replaces string, html []byte) (share.Status, error)
	// SetExpiry and Revoke name link, the link the user saw; they refuse a
	// link that is not the Worker's ([share.ErrForeignLink]) and change
	// nothing when a newer link replaced it ([share.CodeReplaced]).
	SetExpiry(ctx context.Context, ref, link, expires string) (share.Status, error)
	Revoke(ctx context.Context, ref, link string) (share.Status, error)
}

// shareUploads is how many snapshots are read and uploaded at once.
const shareUploads = 2

// maxShareRequest bounds the JSON body of a share write.
const maxShareRequest = 4 << 10

var sha256Hex = regexp.MustCompile(`^[0-9a-f]{64}$`)

// getShare answers an HTML artifact's link state, as the Worker reports it
// now: an active link (address, times, the snapshot's hash), or how the last
// one ended.
func (s *server) getShare(w http.ResponseWriter, r *http.Request, c call) {
	id, path, ok := artifactParams(w, r, c)
	if !ok {
		return
	}
	if s.shares == nil {
		shareNotSetUp(w)
		return
	}
	ref, ok := s.shareRef(r.Context(), w, id, path, true)
	if !ok {
		return
	}
	status, err := s.shares.Status(r.Context(), ref)
	if err != nil {
		s.shareFailure(w, err, false)
		return
	}
	writeShare(w, http.StatusOK, status)
}

// postShareCreate publishes the artifact's current bytes behind a new
// random link. The body names the expiry and the SHA-256 of the version on
// the user's screen: when the file changed since, nothing is published
// (412), so a link never shows a version the user did not see.
func (s *server) postShareCreate(w http.ResponseWriter, r *http.Request, c call) {
	var req struct {
		Expires string `json:"expires"`
		SHA256  string `json:"sha256"`
	}
	id, path, ok := s.shareWrite(w, r, c, &req)
	if !ok {
		return
	}
	if !share.ValidExpiry(req.Expires) || !sha256Hex.MatchString(req.SHA256) {
		writeText(w, http.StatusBadRequest, "Choose an expiry (24h, 7d, 30d, never) and name the version on screen.")
		return
	}
	ref, html, done, ok := s.snapshotOnScreen(w, r, id, path, req.SHA256, "The file changed after you opened it. Update the preview first, then share.")
	if !ok {
		return
	}
	defer done()
	// The Worker call outlives a client that leaves, so the next read of the
	// state sees what happened.
	created, err := s.shares.Create(detached(r.Context()), ref, html, req.Expires)
	if err != nil {
		s.shareFailure(w, err, true)
		return
	}
	writeShare(w, http.StatusCreated, created)
}

// postShareUpdate replaces what the active link shows with the version on
// the user's screen, after they confirmed Update shared version. The
// address and expiry stay. The body names the link on screen, the SHA-256 of
// the version on screen, and the SHA-256 of the version the link showed:
// when the file changed again since, nothing is published (412), and when
// the link shows another version now (another device updated it), the Worker
// changes nothing (409).
func (s *server) postShareUpdate(w http.ResponseWriter, r *http.Request, c call) {
	var req struct {
		URL      string `json:"url"`
		SHA256   string `json:"sha256"`
		Replaces string `json:"replaces"`
	}
	id, path, ok := s.shareWrite(w, r, c, &req)
	if !ok {
		return
	}
	if req.URL == "" || !sha256Hex.MatchString(req.SHA256) || !sha256Hex.MatchString(req.Replaces) {
		writeText(w, http.StatusBadRequest, "Name the link, the version on screen, and the version the link shows.")
		return
	}
	ref, html, done, ok := s.snapshotOnScreen(w, r, id, path, req.SHA256,
		"The file changed again after the version on screen. Update the preview, check the new version, then update the shared version.")
	if !ok {
		return
	}
	defer done()
	updated, err := s.shares.Update(detached(r.Context()), ref, req.URL, req.Replaces, html)
	if err != nil {
		s.shareFailure(w, err, true)
		return
	}
	writeShare(w, http.StatusOK, updated)
}

// snapshotOnScreen reads the artifact again for a publish: an upload slot,
// then the engine's resolve and the read with no wait between, under the
// file's lock. It answers the key, the bytes, and what releases the slot and
// the lock, or false once it answered. The bytes must be the version on the
// user's screen (sha); when the file changed since, nothing is published
// (412 with changed).
func (s *server) snapshotOnScreen(w http.ResponseWriter, r *http.Request, id, path, sha, changed string) (string, []byte, func(), bool) {
	select {
	case s.sharePermits <- struct{}{}:
	case <-r.Context().Done():
		return "", nil, nil, false
	}
	permit := func() { <-s.sharePermits }
	file, ok := s.resolveShareable(r.Context(), w, id, path)
	if !ok {
		permit()
		return "", nil, nil, false
	}
	ref := share.Ref(file.Path)
	release, ok := s.lockShare(w, ref)
	if !ok {
		permit()
		return "", nil, nil, false
	}
	done := func() {
		release()
		permit()
	}
	html, status := readSnapshot(file.Path)
	if status != 0 {
		done()
		switch status {
		case http.StatusRequestEntityTooLarge:
			writeText(w, status, "This file is too large to share (the limit is "+strconv.Itoa(share.MaxBytes>>20)+" MiB).")
		default:
			writeText(w, http.StatusNotFound, "Artifact not found")
		}
		return "", nil, nil, false
	}
	sum := sha256.Sum256(html)
	if hex.EncodeToString(sum[:]) != sha {
		done()
		writeText(w, http.StatusPreconditionFailed, changed)
		return "", nil, nil, false
	}
	return ref, html, done, true
}

// postShareExpiry moves the active link's expiry to the chosen span from now.
func (s *server) postShareExpiry(w http.ResponseWriter, r *http.Request, c call) {
	var req struct {
		Expires string `json:"expires"`
		URL     string `json:"url"`
	}
	id, path, ok := s.shareWrite(w, r, c, &req)
	if !ok {
		return
	}
	if !share.ValidExpiry(req.Expires) || req.URL == "" {
		writeText(w, http.StatusBadRequest, "Choose an expiry (24h, 7d, 30d, never) and name the link to change.")
		return
	}
	ref, ok := s.shareRef(r.Context(), w, id, path, false)
	if !ok {
		return
	}
	release, ok := s.lockShare(w, ref)
	if !ok {
		return
	}
	defer release()
	status, err := s.shares.SetExpiry(detached(r.Context()), ref, req.URL, req.Expires)
	if err != nil {
		s.shareFailure(w, err, true)
		return
	}
	writeShare(w, http.StatusOK, status)
}

// postShareRevoke ends the link the user saw; the Worker deletes the
// snapshot before it answers. Revoking twice answers the state again. It
// works for a listed file that is gone, so its link can still be ended.
func (s *server) postShareRevoke(w http.ResponseWriter, r *http.Request, c call) {
	var req struct {
		URL string `json:"url"`
	}
	id, path, ok := s.shareWrite(w, r, c, &req)
	if !ok {
		return
	}
	if req.URL == "" {
		writeText(w, http.StatusBadRequest, "Name the link to revoke.")
		return
	}
	ref, ok := s.shareRef(r.Context(), w, id, path, true)
	if !ok {
		return
	}
	release, ok := s.lockShare(w, ref)
	if !ok {
		return
	}
	defer release()
	status, err := s.shares.Revoke(detached(r.Context()), ref, req.URL)
	if err != nil {
		s.shareFailure(w, err, true)
		return
	}
	writeShare(w, http.StatusOK, status)
}

// shareWrite runs the checks every share write shares, in order: the path
// id, the query, sharing set up, the concrete thread, the sender's chat
// gate, and the JSON body into req.
func (s *server) shareWrite(w http.ResponseWriter, r *http.Request, c call, req any) (string, string, bool) {
	if c.badID {
		badIDResponse(w)
		return "", "", false
	}
	id, path, ok := artifactParams(w, r, c)
	if !ok {
		return "", "", false
	}
	if s.shares == nil {
		shareNotSetUp(w)
		return "", "", false
	}
	// `active` moves to whichever thread was used last.
	if id == "active" {
		writeText(w, http.StatusBadRequest, "Reopen the thread from its chat to share.")
		return "", "", false
	}
	if !canonicalShareThread(id) {
		writeText(w, http.StatusBadRequest, "Invalid thread ID")
		return "", "", false
	}
	// The feedback gate: an allowlisted user, in an allowlisted group or
	// their own private chat. Threads outside a chat (TUI, workers) have only
	// the Mini App's user allowlist, as for reading them.
	if route, ok := conversation.Parse(id); ok && (s.feedback == nil || !s.feedback.Allows(c.user, route)) {
		writeText(w, http.StatusForbidden, "You cannot share artifacts from this chat")
		return "", "", false
	}
	if !jsonContentType(r.Header.Values("Content-Type")) {
		writeText(w, http.StatusUnsupportedMediaType, "Expected request with `Content-Type: application/json`")
		return "", "", false
	}
	body, err := io.ReadAll(http.MaxBytesReader(w, r.Body, maxShareRequest))
	if err != nil {
		var tooLarge *http.MaxBytesError
		if errors.As(err, &tooLarge) {
			writeText(w, http.StatusRequestEntityTooLarge, "The request body is too large")
			return "", "", false
		}
		writeText(w, http.StatusBadRequest, "Failed to read the request body")
		return "", "", false
	}
	if !decodeStrict(body, req) {
		writeText(w, http.StatusBadRequest, "The request body is not the expected JSON object")
		return "", "", false
	}
	return id, path, true
}

// decodeStrict decodes exactly one JSON object with no unknown fields.
func decodeStrict(body []byte, into any) bool {
	dec := json.NewDecoder(bytes.NewReader(body))
	dec.DisallowUnknownFields()
	if err := dec.Decode(into); err != nil {
		return false
	}
	_, err := dec.Token()
	return errors.Is(err, io.EOF)
}

// canonicalShareThread reports whether a write's thread id is written the
// way the bot writes it, so the chat gate checks the chat the engine will
// resolve: the engine trims ids, and thread files can be found case
// insensitively, so ` telegram-1` or `TELEGRAM-1` would reach chat 1's
// artifacts without being gated as chat 1.
func canonicalShareThread(id string) bool {
	for _, r := range id {
		if unicode.IsSpace(r) || unicode.IsControl(r) {
			return false
		}
	}
	if strings.HasPrefix(strings.ToLower(id), "telegram") {
		route, ok := conversation.Parse(id)
		return ok && conversation.ThreadID(route.Chat, route.Topic) == id
	}
	return true
}

// shareRef is the Worker key of the HTML file a share route names. With
// gone, a file the thread lists as HTML but that is no longer on disk keeps
// its key (from its listed path, the path its link was made from), so its
// link can still be read and revoked.
func (s *server) shareRef(ctx context.Context, w http.ResponseWriter, id, path string, gone bool) (string, bool) {
	resolved, err := s.engine.ArtifactResolve(ctx, id, path)
	if err != nil {
		if code, _, replied := engineCode(err); gone && replied && code == CodeArtifactNotFound && s.listedGoneHTML(ctx, id, path) {
			return share.Ref(path), true
		}
		s.viewFailure(w, err, "Artifact files", "Artifact read failed")
		return "", false
	}
	if !s.shareable(w, id, resolved) {
		return "", false
	}
	return share.Ref(resolved.Path), true
}

// listedGoneHTML reports whether the thread's artifact list names path as
// an HTML file that no longer exists. It reads only what it checks; the list
// itself is the engine's.
func (s *server) listedGoneHTML(ctx context.Context, id, path string) bool {
	if !filepath.IsAbs(path) {
		return false
	}
	body, err := s.engine.ArtifactsList(ctx, id)
	if err != nil {
		return false
	}
	var list struct {
		Artifacts []struct {
			Path   string `json:"path"`
			Mime   string `json:"mime"`
			Exists bool   `json:"exists"`
		} `json:"artifacts"`
	}
	if json.Unmarshal(body, &list) != nil {
		return false
	}
	for _, item := range list.Artifacts {
		if item.Path == path && item.Mime == "text/html" && !item.Exists {
			return true
		}
	}
	return false
}

// resolveShareable asks the engine for the artifact's file, the same check
// as the download route, and refuses anything but HTML.
func (s *server) resolveShareable(ctx context.Context, w http.ResponseWriter, id, path string) (ResolvedArtifact, bool) {
	resolved, err := s.engine.ArtifactResolve(ctx, id, path)
	if err != nil {
		s.viewFailure(w, err, "Artifact files", "Artifact read failed")
		return ResolvedArtifact{}, false
	}
	if !s.shareable(w, id, resolved) {
		return ResolvedArtifact{}, false
	}
	return resolved, true
}

func (s *server) shareable(w http.ResponseWriter, id string, resolved ResolvedArtifact) bool {
	if !filepath.IsAbs(resolved.Path) {
		s.log.Error("Engine resolved an artifact without an absolute path", "thread_id", id)
		writeText(w, http.StatusInternalServerError, "Artifact read failed")
		return false
	}
	// The engine's type for `.html`/`.htm`; Go does not look at the bytes.
	if resolved.Mime != "text/html" {
		writeText(w, http.StatusUnprocessableEntity, "Only HTML artifacts can be shared.")
		return false
	}
	return true
}

// lockShare lets one write per artifact run at a time in this gateway. The
// Worker's conditional writes keep one active link across processes; this
// only turns a double tap into a clear answer.
func (s *server) lockShare(w http.ResponseWriter, ref string) (func(), bool) {
	s.shareMu.Lock()
	_, busy := s.shareBusy[ref]
	if !busy {
		s.shareBusy[ref] = struct{}{}
	}
	s.shareMu.Unlock()
	if busy {
		writeText(w, http.StatusConflict, "Another change to this link is in progress. Try again in a moment.")
		return nil, false
	}
	return func() {
		s.shareMu.Lock()
		delete(s.shareBusy, ref)
		s.shareMu.Unlock()
	}, true
}

// readSnapshot reads the whole artifact, or answers a status: 413 over the
// share limit, 404 when it is gone or not a regular file.
func readSnapshot(path string) ([]byte, int) {
	// No symlink as the last component, even one swapped in after the engine
	// resolved the path; non-blocking so a FIFO cannot hang the open.
	file, err := os.OpenFile(path, os.O_RDONLY|syscall.O_NOFOLLOW|syscall.O_NONBLOCK, 0)
	if err != nil {
		return nil, http.StatusNotFound
	}
	defer file.Close()
	info, err := file.Stat()
	if err != nil || !info.Mode().IsRegular() {
		return nil, http.StatusNotFound
	}
	if info.Size() > share.MaxBytes {
		return nil, http.StatusRequestEntityTooLarge
	}
	data, err := io.ReadAll(io.LimitReader(file, share.MaxBytes+1))
	if err != nil {
		return nil, http.StatusNotFound
	}
	if len(data) > share.MaxBytes {
		return nil, http.StatusRequestEntityTooLarge
	}
	return data, 0
}

func shareNotSetUp(w http.ResponseWriter) {
	writeText(w, http.StatusServiceUnavailable, "Sharing is not set up on this server, or its [telegram.share] settings are not usable (the bot log says why). Run zdx share setup on the bot's machine, then restart the bot.")
}

// writeShare answers a link state. It holds a capability URL: never cached.
func writeShare(w http.ResponseWriter, status int, body share.Status) {
	w.Header().Set("Cache-Control", "no-store")
	w.Header().Set("Referrer-Policy", "no-referrer")
	writeJSON(w, status, body)
}

// shareFailure answers a Worker refusal or a call without an answer. After
// any failed write the Mini App reads the state again, so these texts say
// what to do, not what the link is.
func (s *server) shareFailure(w http.ResponseWriter, err error, write bool) {
	var refused *share.Error
	switch {
	case errors.Is(err, share.ErrForeignLink):
		writeText(w, http.StatusBadRequest, "That is not a link of this share service. Reopen Share.")
	case errors.Is(err, share.ErrUpdateUnsupported):
		writeText(w, http.StatusNotImplemented, "This share service cannot update links yet: its Worker is older than this zdx. Rerun zdx share setup on the bot's machine to update it, or revoke this link and create a new one.")
	case errors.As(err, &refused):
		switch refused.Code {
		case share.CodeAlreadyShared:
			writeText(w, http.StatusConflict, "This file already has an active link.")
		case share.CodeNotShared:
			writeText(w, http.StatusConflict, "This link is no longer active.")
		case share.CodeReplaced:
			writeText(w, http.StatusConflict, "This link was replaced by a newer one.")
		case share.CodeVersionChanged:
			writeText(w, http.StatusConflict, "The link now shows another version, maybe updated from another device. Nothing was changed. Check the link, then update again if you still want to.")
		case share.CodeConflict:
			writeText(w, http.StatusConflict, "The link changed at the same time. Check it and try again.")
		case share.CodeTooLarge:
			writeText(w, http.StatusRequestEntityTooLarge, "This file is too large to share (the limit is "+strconv.Itoa(share.MaxBytes>>20)+" MiB).")
		case share.CodeUnauthorized, share.CodeNotConfigured:
			s.log.Error("Share Worker refused the gateway", "status", refused.HTTPStatus, "code", refused.Code)
			writeText(w, http.StatusBadGateway, "The share service refused this server. Check the admin token in [telegram.share] and the Worker's ADMIN_TOKEN.")
		default:
			s.log.Warn("Share Worker refused a request", "status", refused.HTTPStatus, "code", refused.Code, "message", refused.Message)
			writeText(w, http.StatusBadGateway, "The share service failed. Try again.")
		}
	case errors.Is(err, share.ErrNoAnswer):
		s.log.Warn("Share Worker did not answer", "error", err)
		if write {
			writeText(w, http.StatusGatewayTimeout, "The share service did not answer. The change may still have happened; check the link state again.")
			return
		}
		writeText(w, http.StatusGatewayTimeout, "The share service did not answer. Try again.")
	default:
		s.log.Error("Share request failed", "error", err)
		writeText(w, http.StatusInternalServerError, "Sharing failed. Try again.")
	}
}
