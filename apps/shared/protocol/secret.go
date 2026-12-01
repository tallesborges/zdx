package protocol

import (
	"encoding/base64"
	"errors"
	"fmt"
	"net"
	"net/url"
	"regexp"
	"strings"
	"unicode/utf8"
)

// The secret relay (capability secret_relay) lets `zdx secret fill` ask the
// user for a one-time value (a password, a code, card data) through a Mini
// App form, without the value passing through Telegram chat, a thread, a
// log, or the agent. The engine service only relays: the helper holds an
// ephemeral P-256 key, the form seals the values to it, and the service and
// the gateway see ciphertext only.
//
// Operations (Go only: the engine service answers them itself, Rust never
// sees them):
//
//   - secret_request {thread_id, origin, url, title, fields, note,
//     public_key, ttl_secs}: the helper's connection. The first reply is
//     secret_pending {id, expires_at}; the service then sends the
//     secret_requested event and keeps the connection open until the user
//     answers (secret_answer {sealed}), denies (secret_denied), or the
//     request expires or is cancelled (an error reply with code expired or
//     cancelled). After secret_answer the helper writes one line
//     {"result":"filled"|"failed","detail":...}; the service sends
//     secret_settled with that outcome.
//   - secret_view {id}: the pending request's descriptor (reply secret), or
//     not_found.
//   - secret_answer {id, user_id, deny, sealed}: the Mini App's answer
//     (reply ok), handed to the waiting helper and dropped. not_found when
//     nothing waits, conflict when it was already answered.
//
// Events (renderer and the route thread's subscribers): secret_requested
// {thread_id, route, secret: descriptor} and secret_settled {thread_id,
// route, secret: {id, origin, outcome, detail}}. thread_id is the thread the
// prompt belongs to: the requester, or a worker's owner.
const CapSecretRelay = "secret_relay"

// Secret operation and reply names.
const (
	OpSecretRequest = "secret_request"
	OpSecretView    = "secret_view"
	OpSecretAnswer  = "secret_answer"

	ReplySecretPending = "secret_pending"
	ReplySecretAnswer  = "secret_answer"
	ReplySecretDenied  = "secret_denied"
	ReplySecret        = "secret"

	EventSecretRequested = "secret_requested"
	EventSecretSettled   = "secret_settled"
)

// Secret outcomes in secret_settled.
const (
	SecretFilled    = "filled"
	SecretFailed    = "failed"
	SecretDenied    = "denied"
	SecretExpired   = "expired"
	SecretCancelled = "cancelled"
)

// Secret field kinds. The helper checks the page element against the kind
// (secret.allowedInputTypes); the form shows it.
const (
	SecretPassword   = "password"
	SecretOTP        = "otp"
	SecretCardNumber = "card-number"
	SecretCardCVV    = "card-cvv"
	SecretCardExpiry = "card-expiry"
	SecretPIN        = "pin"
)

// SecretKinds lists every kind.
var SecretKinds = []string{SecretPassword, SecretOTP, SecretCardNumber, SecretCardCVV, SecretCardExpiry, SecretPIN}

// Secret request limits.
const (
	SecretMaxFields   = 8
	SecretDefaultTTL  = 300
	SecretMaxTTL      = 900
	secretMaxLabel    = 200
	secretMaxTitle    = 300
	secretMaxNote     = 500
	secretMaxURL      = 2048
	SecretMaxSealed   = 16 << 10
	secretPublicKeyLn = 65
)

// SecretField is one form field the helper will fill.
type SecretField struct {
	// ID is f1..f8, unique in the request; the sealed values are in field
	// order.
	ID   string `json:"id"`
	Kind string `json:"kind"`
	// Label is the page's text for the field (attacker-controlled: the page
	// wrote it). InputType is the element's type attribute.
	Label     string `json:"label"`
	InputType string `json:"input_type"`
	// FrameOrigin is the origin of the frame that holds the field, read by
	// the helper from the browser, not from page script.
	FrameOrigin string `json:"frame_origin"`
}

// SecretRequest is the body of secret_request.
type SecretRequest struct {
	ThreadID string `json:"thread_id"`
	// Origin is the top-level page origin, URL its origin and path (no
	// query or fragment), Title the page title (page-controlled).
	Origin string        `json:"origin"`
	URL    string        `json:"url"`
	Title  string        `json:"title"`
	Fields []SecretField `json:"fields"`
	// Note is the agent's reason, shown as unverified.
	Note string `json:"note,omitempty"`
	// PublicKey is the helper's ephemeral P-256 key, uncompressed, base64url
	// without padding.
	PublicKey string `json:"public_key"`
	TTLSecs   int    `json:"ttl_secs"`
}

// SecretDescriptor is what a surface shows for a pending request.
type SecretDescriptor struct {
	ID string `json:"id"`
	// ThreadID is the requesting thread.
	ThreadID  string        `json:"thread_id"`
	Origin    string        `json:"origin"`
	URL       string        `json:"url"`
	Title     string        `json:"title"`
	Fields    []SecretField `json:"fields"`
	Note      string        `json:"note,omitempty"`
	PublicKey string        `json:"public_key"`
	CreatedAt int64         `json:"created_at"`
	ExpiresAt int64         `json:"expires_at"`
}

// SealedSecret is the form's answer: its ephemeral public key (raw P-256,
// base64url), the AES-GCM nonce and the ciphertext (both base64url).
type SealedSecret struct {
	PublicKey  string `json:"public_key"`
	IV         string `json:"iv"`
	Ciphertext string `json:"ciphertext"`
}

// SecretAnswer is the body of secret_answer.
type SecretAnswer struct {
	ID     string        `json:"id"`
	UserID int64         `json:"user_id"`
	Deny   bool          `json:"deny,omitempty"`
	Sealed *SealedSecret `json:"sealed,omitempty"`
}

// SecretView is the body of secret_view.
type SecretView struct {
	ID string `json:"id"`
}

// SecretSettled is the secret of a secret_settled event.
type SecretSettled struct {
	ID      string `json:"id"`
	Origin  string `json:"origin"`
	Outcome string `json:"outcome"`
	Detail  string `json:"detail,omitempty"`
}

// SecretResult is the helper's line after it got the answer.
type SecretResult struct {
	Result string `json:"result"`
	Detail string `json:"detail,omitempty"`
}

var (
	secretIDPattern    = regexp.MustCompile(`^s_[A-Za-z0-9_-]{22}$`)
	secretFieldPattern = regexp.MustCompile(`^f[1-8]$`)
)

// ValidSecretID reports whether id has the shape the service hands out:
// `s_` and 128 random bits in base64url, a valid Telegram start parameter.
func ValidSecretID(id string) bool { return secretIDPattern.MatchString(id) }

// SecretOrigin checks that raw is a bare origin a secret may be filled on:
// https, or http on a loopback host. It returns the origin normalized as
// the browser reports it (scheme://host[:port]).
func SecretOrigin(raw string) (string, error) {
	u, err := url.Parse(raw)
	if err != nil || u.Host == "" || u.User != nil || (u.Path != "" && u.Path != "/") || u.RawQuery != "" || u.Fragment != "" {
		return "", fmt.Errorf("%q is not an origin", raw)
	}
	switch u.Scheme {
	case "https":
	case "http":
		if !LoopbackHost(u.Hostname()) {
			return "", fmt.Errorf("%q is not https (plain http is allowed only on localhost)", raw)
		}
	default:
		return "", fmt.Errorf("%q is not https", raw)
	}
	return u.Scheme + "://" + strings.ToLower(u.Host), nil
}

// LoopbackHost reports whether host names this machine (localhost or a
// loopback address).
func LoopbackHost(host string) bool {
	if host == "localhost" {
		return true
	}
	ip := net.ParseIP(host)
	return ip != nil && ip.IsLoopback()
}

// Validate checks a request before the service holds it.
func (r *SecretRequest) Validate() error {
	if r.ThreadID == "" {
		return errors.New("missing thread_id")
	}
	origin, err := SecretOrigin(r.Origin)
	if err != nil {
		return err
	}
	if origin != r.Origin {
		return fmt.Errorf("origin %q is not normalized (%q)", r.Origin, origin)
	}
	u, err := url.Parse(r.URL)
	if err != nil || len(r.URL) > secretMaxURL || u.RawQuery != "" || u.Fragment != "" || u.Scheme+"://"+strings.ToLower(u.Host) != r.Origin {
		return errors.New("url must be the page's origin and path, without query or fragment")
	}
	if err := shortText("title", r.Title, secretMaxTitle); err != nil {
		return err
	}
	if err := shortText("note", r.Note, secretMaxNote); err != nil {
		return err
	}
	if len(r.Fields) == 0 || len(r.Fields) > SecretMaxFields {
		return fmt.Errorf("a request has 1 to %d fields", SecretMaxFields)
	}
	seen := map[string]bool{}
	for _, f := range r.Fields {
		if !secretFieldPattern.MatchString(f.ID) || seen[f.ID] {
			return fmt.Errorf("field id %q must be f1..f%d and unique", f.ID, SecretMaxFields)
		}
		seen[f.ID] = true
		if !knownKind(f.Kind) {
			return fmt.Errorf("field %s: unknown kind %q (use %s)", f.ID, f.Kind, strings.Join(SecretKinds, ", "))
		}
		if err := shortText("label", f.Label, secretMaxLabel); err != nil {
			return err
		}
		if err := shortText("input_type", f.InputType, 32); err != nil {
			return err
		}
		if fo, err := SecretOrigin(f.FrameOrigin); err != nil || fo != f.FrameOrigin {
			return fmt.Errorf("field %s: frame origin %q is not a secure origin", f.ID, f.FrameOrigin)
		}
	}
	key, err := base64.RawURLEncoding.DecodeString(r.PublicKey)
	if err != nil || len(key) != secretPublicKeyLn || key[0] != 4 {
		return errors.New("public_key must be an uncompressed P-256 key in base64url")
	}
	if r.TTLSecs < 30 || r.TTLSecs > SecretMaxTTL {
		return fmt.Errorf("ttl_secs must be 30 to %d", SecretMaxTTL)
	}
	return nil
}

// Validate checks a sealed answer's shape and size (not its content).
func (s *SealedSecret) Validate() error {
	if s == nil {
		return errors.New("missing sealed values")
	}
	if len(s.PublicKey)+len(s.IV)+len(s.Ciphertext) > SecretMaxSealed {
		return errors.New("sealed values are too large")
	}
	key, err := base64.RawURLEncoding.DecodeString(s.PublicKey)
	if err != nil || len(key) != secretPublicKeyLn || key[0] != 4 {
		return errors.New("sealed public_key must be an uncompressed P-256 key in base64url")
	}
	iv, err := base64.RawURLEncoding.DecodeString(s.IV)
	if err != nil || len(iv) != 12 {
		return errors.New("sealed iv must be 12 bytes in base64url")
	}
	ct, err := base64.RawURLEncoding.DecodeString(s.Ciphertext)
	if err != nil || len(ct) < 16 {
		return errors.New("sealed ciphertext must be base64url")
	}
	return nil
}

func knownKind(kind string) bool {
	for _, k := range SecretKinds {
		if k == kind {
			return true
		}
	}
	return false
}

// shortText refuses text that is not UTF-8, too long, or has control
// characters other than tab.
func shortText(name, s string, limit int) error {
	if len(s) > limit || !utf8.ValidString(s) {
		return fmt.Errorf("%s is longer than %d bytes or not UTF-8", name, limit)
	}
	for _, r := range s {
		if r < 0x20 && r != '\t' || r == 0x7f {
			return fmt.Errorf("%s has control characters", name)
		}
	}
	return nil
}
