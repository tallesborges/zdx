// Package share is the gateway's client for the zdx share Worker
// (`apps/share`): it reads, creates, updates, re-times, and revokes the one
// public link of an HTML artifact. The Worker is the only place a link's
// state lives; this package keeps nothing on disk.
//
// Only the gateway's authenticated Mini App routes call it. No agent tool or
// CLI command publishes, and nothing is shared without a user's explicit
// Create, or updated without their confirmed Update shared version.
package share

import (
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net"
	"net/http"
	"net/url"
	"regexp"
	"strconv"
	"strings"
	"time"
)

// MaxBytes is the largest snapshot the Worker accepts (`MAX_BYTES` in
// `apps/share/src/index.ts`). The gateway refuses larger files before it
// reads them.
const MaxBytes = 25 * 1024 * 1024

// MinTokenLength is the shortest admin token the Worker accepts.
const MinTokenLength = 32

// Expiries are the link lifetimes the Worker offers, counted from the
// moment a link is created or changed.
var Expiries = []string{"24h", "7d", "30d", "never"}

// ValidExpiry reports whether value is one of [Expiries].
func ValidExpiry(value string) bool {
	for _, e := range Expiries {
		if e == value {
			return true
		}
	}
	return false
}

// Status is an artifact's link state: Link while a link is active, else
// Ended when the last link expired or was revoked (both nil when it was
// never shared).
type Status struct {
	Link  *Link  `json:"share"`
	Ended *Ended `json:"ended"`
}

// Link is an active public link.
type Link struct {
	URL       string     `json:"url"`
	CreatedAt time.Time  `json:"created_at"`
	ExpiresAt *time.Time `json:"expires_at"`
	// SHA256 is the snapshot's hash: the version of the file the link shows.
	SHA256    string `json:"sha256"`
	SizeBytes int64  `json:"size_bytes"`
	// UpdatedAt is when the snapshot was last replaced in place, nil when
	// never (or when the Worker predates updates).
	UpdatedAt *time.Time `json:"updated_at"`
}

// Ended says why the last link stopped working.
type Ended struct {
	Reason string    `json:"reason"`
	At     time.Time `json:"at"`
}

// Worker error codes the gateway acts on.
const (
	CodeAlreadyShared = "already_shared"
	CodeNotShared     = "not_shared"
	// CodeReplaced: the change named a link that a newer one replaced.
	CodeReplaced = "replaced"
	// CodeVersionChanged: an update named a snapshot the link no longer
	// shows (another device updated it).
	CodeVersionChanged = "version_changed"
	CodeConflict       = "conflict"
	CodeTooLarge       = "too_large"
	CodeUnauthorized   = "unauthorized"
	CodeNotConfigured  = "not_configured"
)

// Error is a refusal the Worker answered.
type Error struct {
	HTTPStatus int
	Code       string
	Message    string
	// Current is the artifact's link state, when the Worker sent it.
	Current *Status
}

func (e *Error) Error() string {
	return fmt.Sprintf("share worker answered %d %s: %s", e.HTTPStatus, e.Code, e.Message)
}

// ErrForeignLink is a link that is not one of this Worker's: a change must
// name the link the user saw, as the Worker answered it.
var ErrForeignLink = errors.New("not a link of this share service")

// ErrNoAnswer wraps a request that got no usable answer (unreachable,
// timeout, unreadable reply). A write may still have happened: read the
// status again before saying what the link is.
var ErrNoAnswer = errors.New("share worker did not answer")

// ErrUpdateUnsupported is a Worker deployed before links could be updated
// (it answers 405 to the update). It changed nothing.
var ErrUpdateUnsupported = errors.New("the share worker cannot update links")

// Client talks to the Worker's admin API.
type Client struct {
	base  *url.URL
	token string
	http  *http.Client
}

// New checks the base URL (https, or http on a loopback host for local
// testing) and the admin token.
func New(baseURL, token string) (*Client, error) {
	base, err := url.Parse(strings.TrimRight(baseURL, "/"))
	if err != nil || base.Host == "" || base.User != nil || base.RawQuery != "" || base.Fragment != "" || (base.Path != "" && base.Path != "/") {
		return nil, fmt.Errorf("share base_url %q must be an origin such as https://share.zdx.dev", baseURL)
	}
	switch base.Scheme {
	case "https":
	case "http":
		if !loopback(base.Hostname()) {
			return nil, fmt.Errorf("share base_url %q must use https (http only on localhost)", baseURL)
		}
	default:
		return nil, fmt.Errorf("share base_url %q must use https", baseURL)
	}
	base.Path = ""
	if len(token) < MinTokenLength {
		return nil, fmt.Errorf("share admin token must have at least %d characters", MinTokenLength)
	}
	return &Client{base: base, token: token, http: &http.Client{
		// Never follow a redirect with the admin token.
		CheckRedirect: func(*http.Request, []*http.Request) error { return http.ErrUseLastResponse },
	}}, nil
}

// Origin is where public links live.
func (c *Client) Origin() string { return c.base.String() }

func loopback(host string) bool {
	if host == "localhost" {
		return true
	}
	ip := net.ParseIP(host)
	return ip != nil && ip.IsLoopback()
}

// Ref is the opaque id the Worker keys an artifact's link by: the SHA-256 of
// the file's absolute path, so one file has one link whichever thread shows
// it, and the path itself never leaves the Mac.
func Ref(absolutePath string) string {
	sum := sha256.Sum256([]byte("zdx-share-ref-v1\x00" + absolutePath))
	return hex.EncodeToString(sum[:])
}

// Timeouts for one admin call; an upload gets longer.
const (
	callTimeout   = 15 * time.Second
	uploadTimeout = 90 * time.Second
)

// What an answer must show for the call to count as done.
type expect int

const (
	anyState expect = iota
	activeLink
	// endedLink: no active link and a record of how it ended. A Worker that
	// does not read the link's state (an older Worker after an update) answers
	// "never shared" without ending anything; that is not a revoke.
	endedLink
)

// Status reads the artifact's link state.
func (c *Client) Status(ctx context.Context, ref string) (Status, error) {
	return c.do(ctx, http.MethodGet, ref, nil, nil, nil, callTimeout, anyState)
}

// Create uploads html as a new snapshot with a new random link. It fails
// with [CodeAlreadyShared] while another link is active.
func (c *Client) Create(ctx context.Context, ref string, html []byte, expires string) (Status, error) {
	if !ValidExpiry(expires) {
		return Status{}, fmt.Errorf("invalid expiry %q", expires)
	}
	sum := sha256.Sum256(html)
	headers := http.Header{}
	headers.Set("Content-Type", "text/html")
	headers.Set("X-Zdx-Sha256", hex.EncodeToString(sum[:]))
	return c.do(ctx, http.MethodPost, ref, url.Values{"expires": {expires}}, headers, html, uploadTimeout, activeLink)
}

// Update replaces the snapshot of link, the active link the user saw, with
// html. The address and expiry stay. replaces is the SHA-256 of the snapshot
// the user saw that link show: the Worker changes nothing when the link shows
// another one ([CodeVersionChanged]), no longer is active ([CodeNotShared]),
// or was replaced by a newer link ([CodeReplaced]). When the link already
// shows html, it answers the state, so a retry is safe.
func (c *Client) Update(ctx context.Context, ref, link, replaces string, html []byte) (Status, error) {
	if !hexPattern.MatchString(replaces) {
		return Status{}, fmt.Errorf("invalid snapshot hash %q", replaces)
	}
	id, err := c.LinkID(link)
	if err != nil {
		return Status{}, err
	}
	sum := sha256.Sum256(html)
	digest := hex.EncodeToString(sum[:])
	headers := http.Header{}
	headers.Set("Content-Type", "text/html")
	headers.Set("X-Zdx-Sha256", digest)
	headers.Set("X-Zdx-Link-Id", id)
	headers.Set("X-Zdx-Replaces", replaces)
	status, err := c.do(ctx, http.MethodPut, ref, nil, headers, html, uploadTimeout, activeLink)
	var refused *Error
	if errors.As(err, &refused) && refused.HTTPStatus == http.StatusMethodNotAllowed {
		return Status{}, ErrUpdateUnsupported
	}
	if err != nil {
		return Status{}, err
	}
	if status.Link.URL != link || status.Link.SHA256 != digest {
		return Status{}, fmt.Errorf("%w: the answer does not show the update", ErrNoAnswer)
	}
	return status, nil
}

// SetExpiry moves the expiry of link, the active link the user saw, to
// expires from now. It fails with [CodeNotShared] when no link is active and
// [CodeReplaced] when a newer link replaced it.
func (c *Client) SetExpiry(ctx context.Context, ref, link, expires string) (Status, error) {
	if !ValidExpiry(expires) {
		return Status{}, fmt.Errorf("invalid expiry %q", expires)
	}
	id, err := c.LinkID(link)
	if err != nil {
		return Status{}, err
	}
	body, _ := json.Marshal(map[string]string{"expires": expires})
	headers := http.Header{}
	headers.Set("Content-Type", "application/json")
	headers.Set("X-Zdx-Link-Id", id)
	return c.do(ctx, http.MethodPatch, ref, nil, headers, body, callTimeout, activeLink)
}

// Revoke ends link, the active link the user saw, and deletes its
// snapshots. When that link is no longer active it answers the state, so a
// retry is safe; when a newer link replaced it, it fails with [CodeReplaced]
// and changes nothing. Only an answer that records how the link ended
// counts as done.
func (c *Client) Revoke(ctx context.Context, ref, link string) (Status, error) {
	id, err := c.LinkID(link)
	if err != nil {
		return Status{}, err
	}
	headers := http.Header{}
	headers.Set("X-Zdx-Link-Id", id)
	return c.do(ctx, http.MethodDelete, ref, nil, headers, nil, callTimeout, endedLink)
}

// LinkID is what the Worker names a link by in a change: the SHA-256 of its
// token. Only links of this Worker's origin have one.
func (c *Client) LinkID(link string) (string, error) {
	prefix := c.base.String() + "/s/"
	token, ok := strings.CutPrefix(link, prefix)
	if !ok || !tokenPattern.MatchString(token) {
		return "", ErrForeignLink
	}
	sum := sha256.Sum256([]byte(token))
	return hex.EncodeToString(sum[:]), nil
}

func (c *Client) do(ctx context.Context, method, ref string, query url.Values, headers http.Header, body []byte, timeout time.Duration, want expect) (Status, error) {
	if !hexPattern.MatchString(ref) {
		return Status{}, fmt.Errorf("invalid artifact ref")
	}
	target := *c.base
	target.Path = "/api/v1/artifacts/" + ref + "/share"
	target.RawQuery = query.Encode()
	ctx, cancel := context.WithTimeout(ctx, timeout)
	defer cancel()
	var reader io.Reader
	if body != nil {
		reader = bytes.NewReader(body)
	}
	req, err := http.NewRequestWithContext(ctx, method, target.String(), reader)
	if err != nil {
		return Status{}, err
	}
	for key, values := range headers {
		req.Header[key] = values
	}
	req.Header.Set("Authorization", "Bearer "+c.token)
	req.Header.Set("Accept", "application/json")
	if body != nil {
		req.ContentLength = int64(len(body))
	}
	res, err := c.http.Do(req)
	if err != nil {
		return Status{}, fmt.Errorf("%w: %s %s: %w", ErrNoAnswer, method, c.base.Host, unwrapURLError(err))
	}
	defer res.Body.Close()
	data, err := io.ReadAll(io.LimitReader(res.Body, 64<<10))
	if err != nil {
		return Status{}, fmt.Errorf("%w: read answer: %w", ErrNoAnswer, err)
	}
	if res.StatusCode == http.StatusOK || res.StatusCode == http.StatusCreated {
		status, err := c.decode(data)
		if err != nil {
			return Status{}, fmt.Errorf("%w: %w", ErrNoAnswer, err)
		}
		// A success that does not show what the call did is not believed:
		// the caller reads the state again rather than report it done.
		if (want == activeLink && status.Link == nil) || (want == endedLink && (status.Link != nil || status.Ended == nil)) {
			return Status{}, fmt.Errorf("%w: the answer does not show the change", ErrNoAnswer)
		}
		return status, nil
	}
	var refusal struct {
		Error   string  `json:"error"`
		Message string  `json:"message"`
		Status  *Status `json:"status"`
	}
	if err := json.Unmarshal(data, &refusal); err != nil || refusal.Error == "" {
		return Status{}, &Error{HTTPStatus: res.StatusCode, Code: "", Message: "unexpected answer (" + strconv.Itoa(res.StatusCode) + ")"}
	}
	shareErr := &Error{HTTPStatus: res.StatusCode, Code: refusal.Error, Message: refusal.Message}
	if refusal.Status != nil && c.check(*refusal.Status) == nil {
		shareErr.Current = refusal.Status
	}
	return Status{}, shareErr
}

// decode reads a status answer: both members present (null or an object),
// nothing else accepted as "not shared".
func (c *Client) decode(data []byte) (Status, error) {
	var members map[string]json.RawMessage
	if err := json.Unmarshal(data, &members); err != nil || members == nil {
		return Status{}, errors.New("unreadable answer")
	}
	if _, ok := members["share"]; !ok {
		return Status{}, errors.New("answer without share")
	}
	if _, ok := members["ended"]; !ok {
		return Status{}, errors.New("answer without ended")
	}
	var status Status
	if err := json.Unmarshal(data, &status); err != nil {
		return Status{}, fmt.Errorf("unreadable answer: %w", err)
	}
	if err := c.check(status); err != nil {
		return Status{}, err
	}
	return status, nil
}

var tokenPattern = regexp.MustCompile(`^[A-Za-z0-9_-]{43}$`)
var hexPattern = regexp.MustCompile(`^[0-9a-f]{64}$`)

// check refuses a status the Mini App must not show: a link outside this
// Worker's origin, or a malformed one.
func (c *Client) check(status Status) error {
	if status.Link != nil && status.Ended != nil {
		return errors.New("status has both a link and an end")
	}
	if link := status.Link; link != nil {
		prefix := c.base.String() + "/s/"
		if !strings.HasPrefix(link.URL, prefix) || !tokenPattern.MatchString(strings.TrimPrefix(link.URL, prefix)) {
			return errors.New("link is not a share link of the configured origin")
		}
		if !hexPattern.MatchString(link.SHA256) || link.CreatedAt.IsZero() || link.SizeBytes < 0 || (link.UpdatedAt != nil && link.UpdatedAt.IsZero()) {
			return errors.New("malformed link")
		}
	}
	if ended := status.Ended; ended != nil && ((ended.Reason != "expired" && ended.Reason != "revoked") || ended.At.IsZero()) {
		return errors.New("unknown end reason")
	}
	return nil
}

// unwrapURLError drops the request URL from transport errors, keeping logs
// to the host the caller names.
func unwrapURLError(err error) error {
	var urlErr *url.Error
	if errors.As(err, &urlErr) {
		return urlErr.Err
	}
	return err
}
