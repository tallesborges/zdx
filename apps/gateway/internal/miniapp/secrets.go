package miniapp

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"io"
	"net/http"
	"strconv"
	"strings"

	"github.com/tallesborges/zdx/apps/shared/protocol"
)

// SecretRelay is the engine side of the secret routes (capability
// secret_relay). The routes never see a value: the form seals the values
// to the waiting helper's key, and the relay hands the ciphertext on.
type SecretRelay interface {
	// SecretView returns the pending request's descriptor
	// (protocol.SecretDescriptor JSON).
	SecretView(ctx context.Context, id string) (json.RawMessage, error)
	// SecretAnswer hands the sealed answer or a denial to the helper.
	SecretAnswer(ctx context.Context, req SecretAnswer) error
}

// SecretAnswer is one answer to a secret request.
type SecretAnswer struct {
	ID     string
	UserID int64
	Deny   bool
	Sealed *protocol.SealedSecret
}

// secretBodyLimit bounds an answer body: the sealed values and their key.
const secretBodyLimit = protocol.SecretMaxSealed + 1024

// secretSkewSecs is how much older than the request the form's initData
// may be (clock differences between Telegram and this machine).
const secretSkewSecs = 30

// secretAuth adds the secret routes' checks to the normal authorization:
// the signed initData must come from opening this request's own link
// (start_param), and the request must exist and be newer than the form's
// opening (auth_date), so an initData kept from an older opening cannot
// answer it.
func (s *server) secretAuth(w http.ResponseWriter, r *http.Request, c call) (protocol.SecretDescriptor, json.RawMessage, bool) {
	noStore(w)
	if c.badID || !protocol.ValidSecretID(c.id) {
		writeText(w, http.StatusBadRequest, "Invalid secret request id")
		return protocol.SecretDescriptor{}, nil, false
	}
	start, authDate := initDataStart(r)
	if start != c.id {
		writeText(w, http.StatusForbidden, "This form belongs to another secret request. Open it from its Telegram message.")
		return protocol.SecretDescriptor{}, nil, false
	}
	if s.secrets == nil {
		unavailable(w, "The secret relay")
		return protocol.SecretDescriptor{}, nil, false
	}
	body, err := s.secrets.SecretView(r.Context(), c.id)
	if err != nil {
		s.viewFailure(w, err, "The secret relay", "Secret request lookup failed")
		return protocol.SecretDescriptor{}, nil, false
	}
	var desc protocol.SecretDescriptor
	if json.Unmarshal(body, &desc) != nil || desc.ID != c.id {
		s.log.Warn("secret relay answered a malformed descriptor", "id", c.id)
		writeText(w, http.StatusInternalServerError, "Secret request lookup failed")
		return protocol.SecretDescriptor{}, nil, false
	}
	if authDate < desc.CreatedAt-secretSkewSecs {
		writeText(w, http.StatusForbidden, "This form was opened before the request. Open it again from its Telegram message.")
		return protocol.SecretDescriptor{}, nil, false
	}
	return desc, body, true
}

func noStore(w http.ResponseWriter) {
	w.Header().Set("Cache-Control", "no-store")
	w.Header().Set("Referrer-Policy", "no-referrer")
}

// getSecret is `GET /api/secrets/{id}`: what the form shows before the
// user types.
func (s *server) getSecret(w http.ResponseWriter, r *http.Request, c call) {
	_, body, ok := s.secretAuth(w, r, c)
	if !ok {
		return
	}
	writeRawJSON(w, http.StatusOK, body)
}

// postSecretAnswer is `POST /api/secrets/{id}/answer`: `{"deny":true}` or
// `{"sealed":{"public_key","iv","ciphertext"}}`. The body is never logged.
func (s *server) postSecretAnswer(w http.ResponseWriter, r *http.Request, c call) {
	if _, _, ok := s.secretAuth(w, r, c); !ok {
		return
	}
	raw, err := io.ReadAll(http.MaxBytesReader(w, r.Body, secretBodyLimit))
	if err != nil {
		writeText(w, http.StatusRequestEntityTooLarge, "The answer is too large")
		return
	}
	defer clear(raw)
	var body struct {
		Deny   bool                   `json:"deny"`
		Sealed *protocol.SealedSecret `json:"sealed"`
	}
	dec := json.NewDecoder(bytes.NewReader(raw))
	dec.DisallowUnknownFields()
	if err := dec.Decode(&body); err != nil {
		writeText(w, http.StatusBadRequest, "The answer is not valid JSON")
		return
	}
	if !body.Deny {
		if err := body.Sealed.Validate(); err != nil {
			writeText(w, http.StatusBadRequest, "Invalid answer: "+err.Error())
			return
		}
	} else {
		body.Sealed = nil
	}
	err = s.secrets.SecretAnswer(detached(r.Context()), SecretAnswer{ID: c.id, UserID: c.user, Deny: body.Deny, Sealed: body.Sealed})
	if err != nil {
		if errors.Is(err, ErrUnavailable) {
			unavailable(w, "The secret relay")
			return
		}
		if code, message, ok := engineCode(err); ok && message != "" {
			switch code {
			case CodeNotFound:
				writeText(w, http.StatusNotFound, message)
				return
			case CodeConflict:
				writeText(w, http.StatusConflict, message)
				return
			case CodeInvalid:
				writeText(w, http.StatusBadRequest, message)
				return
			}
		}
		s.log.Warn("secret relay answer failed", "id", c.id, "error", err)
		writeText(w, http.StatusBadGateway, "The answer could not be handed to the helper")
		return
	}
	status := "answered"
	if body.Deny {
		status = "denied"
	}
	writeJSON(w, http.StatusOK, map[string]string{"status": status})
}

// initDataStart reads the signed start_param and auth_date of a request
// that passed authorize.
func initDataStart(r *http.Request) (string, int64) {
	value, _ := visibleHeader(r.Header.Values("Authorization"))
	_, initData, _ := strings.Cut(value, " ")
	start, date := "", int64(0)
	for _, p := range parseFormPairs(initData) {
		switch p.key {
		case "start_param":
			start = p.value
		case "auth_date":
			date, _ = strconv.ParseInt(strings.TrimPrefix(p.value, "+"), 10, 64)
		}
	}
	return start, date
}
