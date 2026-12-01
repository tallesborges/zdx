package secret

import (
	"bufio"
	"bytes"
	"context"
	"crypto/rand"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net"
	"os/exec"
	"regexp"
	"slices"
	"strings"
	"time"

	"github.com/tallesborges/zdx/apps/shared/protocol"
	"github.com/tallesborges/zdx/apps/shared/socket"
)

// Field is one `--field TARGET=ask:KIND`.
type Field struct {
	Target string
	Kind   string
}

// Options is one `zdx secret fill`.
type Options struct {
	// CDP is the browser's DevTools endpoint (loopback only).
	CDP string
	// Session is the playwright-cli session whose snapshot refs the targets
	// name. Needed for refs; css= targets do not use it.
	Session string
	Fields  []Field
	// Submit is the button pressed after the fill (required).
	Submit string
	Note   string
	TTL    time.Duration
	// Settle is how long the helper waits after the submit for the fields
	// to leave the page before it clears what is left.
	Settle   time.Duration
	ThreadID string
	Home     string
	// PlaywrightCLI is the playwright-cli command (program and leading
	// arguments).
	PlaywrightCLI []string
	// Progress gets the lines a waiting agent sees (no values).
	Progress io.Writer
}

// Result is what the agent sees: never a value, its length, or a hash.
type Result struct {
	OK      bool          `json:"ok"`
	Request string        `json:"request,omitempty"`
	Origin  string        `json:"origin,omitempty"`
	Fields  []FieldResult `json:"fields,omitempty"`
	// Submitted: the submit was pressed. ClearedAfterSubmit counts the
	// filled fields still in the page after the settle wait, which the
	// helper emptied.
	Submitted          bool   `json:"submitted"`
	ClearedAfterSubmit int    `json:"cleared_after_submit"`
	PageAfter          string `json:"page_after,omitempty"`
	Error              string `json:"error,omitempty"`
	Message            string `json:"message,omitempty"`
}

// FieldResult is one field's outcome.
type FieldResult struct {
	Target string `json:"target"`
	Kind   string `json:"kind"`
	Label  string `json:"label"`
	Filled bool   `json:"filled"`
}

// Error codes of a failed Result.
const (
	ErrUsage          = "usage"
	ErrTargetNotFound = "target_not_found"
	ErrFieldNotAllow  = "field_not_allowed"
	ErrOrigin         = "origin_not_allowed"
	ErrRelay          = "relay_unavailable"
	ErrDenied         = "denied_by_user"
	ErrExpired        = "expired"
	ErrCancelled      = "cancelled"
	ErrChanged        = "page_changed"
	ErrFill           = "fill_failed"
)

type failure struct{ code, msg string }

func (f *failure) Error() string { return f.code + ": " + f.msg }

func fail(code, format string, args ...any) error {
	return &failure{code: code, msg: fmt.Sprintf(format, args...)}
}

// allowedTypes are the input types each kind may fill. A password goes
// only into a password input; codes and card data also into the text-like
// inputs sites use for them.
var allowedTypes = map[string][]string{
	protocol.SecretPassword:   {"password"},
	protocol.SecretOTP:        {"", "text", "tel", "number", "password"},
	protocol.SecretPIN:        {"", "text", "tel", "number", "password"},
	protocol.SecretCardNumber: {"", "text", "tel", "number", "password"},
	protocol.SecretCardCVV:    {"", "text", "tel", "number", "password"},
	protocol.SecretCardExpiry: {"", "text", "tel", "month"},
}

var refPattern = regexp.MustCompile(`^[a-z][a-z0-9]{0,15}$`)

// ParseField reads `TARGET=ask:KIND`.
func ParseField(raw string) (Field, error) {
	i := strings.LastIndex(raw, "=ask:")
	if i <= 0 {
		return Field{}, fmt.Errorf("--field %q: use TARGET=ask:KIND (KIND: %s)", raw, strings.Join(protocol.SecretKinds, ", "))
	}
	f := Field{Target: raw[:i], Kind: raw[i+len("=ask:"):]}
	if !slices.Contains(protocol.SecretKinds, f.Kind) {
		return Field{}, fmt.Errorf("--field %q: unknown kind %q (use %s)", raw, f.Kind, strings.Join(protocol.SecretKinds, ", "))
	}
	return f, checkTarget(f.Target)
}

func checkTarget(t string) error {
	if css, ok := strings.CutPrefix(t, "css="); ok {
		if css == "" {
			return errors.New("empty css= selector")
		}
		return nil
	}
	if !refPattern.MatchString(t) {
		return fmt.Errorf("target %q is neither a snapshot ref (e12) nor css=SELECTOR", t)
	}
	return nil
}

func (o *Options) validate() error {
	if o.CDP == "" {
		return errors.New("--cdp is required (the browser's DevTools endpoint, http://127.0.0.1:PORT)")
	}
	if len(o.Fields) == 0 || len(o.Fields) > protocol.SecretMaxFields {
		return fmt.Errorf("give 1 to %d --field", protocol.SecretMaxFields)
	}
	if o.Submit == "" {
		return errors.New("--submit is required: the secret fill is the last step on a form")
	}
	if err := checkTarget(o.Submit); err != nil {
		return err
	}
	for _, t := range o.targets() {
		if !strings.HasPrefix(t, "css=") && o.Session == "" {
			return fmt.Errorf("target %s is a snapshot ref: give its playwright-cli --session", t)
		}
	}
	if o.ThreadID == "" {
		return errors.New("no thread: run it from a ZDX agent turn (ZDX_THREAD_ID) or pass --thread")
	}
	if o.TTL < 30*time.Second || o.TTL > protocol.SecretMaxTTL*time.Second {
		return fmt.Errorf("--timeout must be 30s to %ds", protocol.SecretMaxTTL)
	}
	return nil
}

func (o *Options) targets() []string {
	out := []string{}
	for _, f := range o.Fields {
		out = append(out, f.Target)
	}
	return append(out, o.Submit)
}

// Fill runs one secret fill and returns what the agent may see.
func Fill(ctx context.Context, o Options) Result {
	res := Result{}
	for _, f := range o.Fields {
		res.Fields = append(res.Fields, FieldResult{Target: f.Target, Kind: f.Kind})
	}
	err := fill(ctx, o, &res)
	if err != nil {
		var f *failure
		if errors.As(err, &f) {
			res.Error, res.Message = f.code, f.msg
		} else {
			res.Error, res.Message = ErrFill, err.Error()
		}
		return res
	}
	res.OK = true
	return res
}

func fill(ctx context.Context, o Options, res *Result) error {
	if err := o.validate(); err != nil {
		return fail(ErrUsage, "%v", err)
	}
	selectors, err := tag(ctx, o)
	if err != nil {
		return err
	}
	b, err := openBrowser(ctx, o.CDP)
	if err != nil {
		return fail(ErrTargetNotFound, "%v", err)
	}
	defer b.close()

	all := o.targets()
	found := make([]element, len(all))
	for i, t := range all {
		css, isCSS := strings.CutPrefix(t, "css=")
		sel := css
		if !isCSS {
			sel = `[data-zdx-secret="` + selectors[t] + `"]`
		}
		matches, err := b.find(ctx, sel, isCSS)
		if err != nil {
			return fail(ErrTargetNotFound, "%s: %v", t, err)
		}
		if len(matches) != 1 {
			return fail(ErrTargetNotFound, "%s matches %d elements in the browser; it must match exactly one", t, len(matches))
		}
		found[i] = matches[0]
	}
	fields, submit := found[:len(o.Fields)], found[len(o.Fields)]
	defer untag(b, found)

	page := submit.page
	origin, ok := secureOrigin(submit.topFrame.Origin)
	if !ok {
		return fail(ErrOrigin, "the page origin %q is not https (plain http only on localhost)", submit.topFrame.Origin)
	}
	for i, e := range found {
		if e.page.ID != page.ID || e.topFrame.Origin != origin {
			return fail(ErrTargetNotFound, "%s is not on the same page as the submit button", all[i])
		}
		if _, ok := secureOrigin(e.frame.Origin); !ok {
			return fail(ErrOrigin, "%s is in a frame of %q, which is not https", all[i], e.frame.Origin)
		}
	}
	descFields := make([]protocol.SecretField, len(fields))
	for i, e := range fields {
		kind := o.Fields[i].Kind
		m := e.meta
		if m.Tag != "INPUT" || m.Disabled || m.ReadOnly || m.Hidden || !slices.Contains(allowedTypes[kind], m.Type) {
			return fail(ErrFieldNotAllow, "%s is a %s (type %q%s), which cannot take a %s", o.Fields[i].Target, strings.ToLower(m.Tag), m.Type, stateNote(m), kind)
		}
		res.Fields[i].Label = m.Label
		descFields[i] = protocol.SecretField{ID: fmt.Sprintf("f%d", i+1), Kind: kind, Label: m.Label, InputType: m.Type, FrameOrigin: e.frame.Origin}
	}
	sm := submit.meta
	isButton := sm.Tag == "BUTTON" || (sm.Tag == "INPUT" && slices.Contains([]string{"submit", "button", "image"}, sm.Type)) || sm.Role == "button"
	if !isButton || sm.Disabled || sm.Hidden {
		return fail(ErrFieldNotAllow, "--submit %s is not an enabled button", o.Submit)
	}
	res.Origin = origin

	until := time.Now().Add(o.TTL + 2*time.Minute)
	release, err := takeLease(o.Home, o.Session, until)
	if err != nil {
		return fail(ErrFill, "write the lease: %v", err)
	}
	defer release()

	key, err := newKey()
	if err != nil {
		return err
	}
	req := protocol.SecretRequest{
		ThreadID: o.ThreadID, Origin: origin, URL: pageURL(submit.topFrame.URL), Title: clip(page.Title, 300),
		Fields: descFields, Note: clip(o.Note, 500), PublicKey: publicKey(key), TTLSecs: int(o.TTL / time.Second),
	}
	if err := req.Validate(); err != nil {
		return fail(ErrUsage, "%v", err)
	}
	relay, err := openRelay(ctx, o.Home, req)
	if err != nil {
		return err
	}
	defer relay.close()
	res.Request = relay.id
	fmt.Fprintf(o.Progress, "zdx secret: waiting for the user to enter %d value(s) for %s in Telegram (request %s, expires %s)\n",
		len(fields), origin, relay.id, time.Unix(relay.expires, 0).Format("15:04:05"))

	sealed, err := relay.wait(ctx, o.TTL+time.Minute)
	if err != nil {
		return err
	}
	values, plain, err := open(key, relay.id, origin, len(fields), sealed)
	if err != nil {
		relay.result(protocol.SecretFailed, "the values could not be opened")
		return fail(ErrFill, "%v", err)
	}
	defer clear(plain)

	filled, err := fillFields(ctx, b, fields, values)
	clear(plain)
	for _, i := range filled {
		res.Fields[i].Filled = true
	}
	if len(filled) > 0 {
		_ = taint(o.Home, o.Session)
	}
	if err != nil {
		clearFields(b, fields, filled)
		relay.result(protocol.SecretFailed, failureCode(err))
		return err
	}
	obj, err := b.unchanged(ctx, submit)
	if err == nil {
		err = b.click(ctx, submit, obj)
	}
	if err != nil {
		clearFields(b, fields, filled)
		relay.result(protocol.SecretFailed, "the submit button could not be pressed")
		return fail(ErrChanged, "the submit button: %v", err)
	}
	res.Submitted = true
	b.settle(ctx, fields, o.Settle)
	res.ClearedAfterSubmit = clearFields(b, fields, filled)
	if s, err := b.session(ctx, page); err == nil {
		if frames, err := b.frames(ctx, s); err == nil {
			res.PageAfter = pageURL(frames[0].URL)
		}
	}
	relay.result(protocol.SecretFilled, "")
	return nil
}

func stateNote(m elementMeta) string {
	switch {
	case m.Disabled:
		return ", disabled"
	case m.ReadOnly:
		return ", read-only"
	case m.Hidden:
		return ", hidden"
	}
	return ""
}

func failureCode(err error) string {
	var f *failure
	if errors.As(err, &f) {
		return f.code
	}
	return ErrFill
}

// fillFields types each value into its field and reports the indexes it
// filled.
func fillFields(ctx context.Context, b *browser, fields []element, values [][]byte) ([]int, error) {
	var filled []int
	for i, e := range fields {
		obj, err := b.unchanged(ctx, e)
		if err != nil {
			return filled, fail(ErrChanged, "%v", err)
		}
		focused, err := b.fn(ctx, e, obj, focusJS)
		if err != nil || !focused {
			return filled, fail(ErrFill, "field %d could not be focused", i+1)
		}
		if len(values[i]) == 0 {
			continue
		}
		if err := b.insert(ctx, e, values[i]); err != nil {
			return filled, fail(ErrFill, "field %d: %v", i+1, err)
		}
		filled = append(filled, i)
		ok, err := b.fn(ctx, e, obj, hasValueJS)
		if err != nil || !ok {
			return filled, fail(ErrFill, "field %d did not take the value", i+1)
		}
	}
	return filled, nil
}

// clearFields empties the filled fields still in the page and returns how
// many it emptied.
func clearFields(b *browser, fields []element, filled []int) int {
	ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
	defer cancel()
	n := 0
	for _, i := range filled {
		obj, err := b.resolve(ctx, fields[i])
		if err != nil {
			continue
		}
		if ok, err := b.fn(ctx, fields[i], obj, clearJS); err == nil && ok {
			n++
		}
	}
	return n
}

func untag(b *browser, found []element) {
	ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
	defer cancel()
	for _, e := range found {
		if obj, err := b.resolve(ctx, e); err == nil {
			_, _ = b.fn(ctx, e, obj, untagJS)
		}
	}
}

func clip(s string, n int) string {
	s = strings.Map(func(r rune) rune {
		if r < 0x20 || r == 0x7f {
			return ' '
		}
		return r
	}, s)
	for len(s) > n {
		_, size := lastRune(s)
		s = s[:len(s)-size]
	}
	return s
}

func lastRune(s string) (rune, int) {
	for i := len(s) - 1; i >= 0; i-- {
		if s[i]&0xC0 != 0x80 {
			return rune(s[i]), len(s) - i
		}
	}
	return 0, len(s)
}

// tag marks each snapshot ref's element with a random attribute through
// playwright-cli (the only thing that knows the refs), so the helper's own
// DevTools connection can find it. css= targets need no tag.
func tag(ctx context.Context, o Options) (map[string]string, error) {
	out := map[string]string{}
	for _, t := range o.targets() {
		if strings.HasPrefix(t, "css=") {
			continue
		}
		if _, done := out[t]; done {
			continue
		}
		var n [8]byte
		if _, err := rand.Read(n[:]); err != nil {
			return nil, err
		}
		nonce := hex.EncodeToString(n[:])
		fn := `el => { el.setAttribute("data-zdx-secret", "` + nonce + `"); return true }`
		args := append(slices.Clone(o.PlaywrightCLI[1:]), "-s="+o.Session, "eval", "--raw", fn, t)
		cctx, cancel := context.WithTimeout(ctx, 60*time.Second)
		cmd := exec.CommandContext(cctx, o.PlaywrightCLI[0], args...)
		var stdout, stderr bytes.Buffer
		cmd.Stdout, cmd.Stderr = &stdout, &stderr
		err := cmd.Run()
		cancel()
		if err != nil || strings.TrimSpace(stdout.String()) != "true" {
			msg := strings.TrimSpace(stdout.String() + " " + stderr.String())
			msg = strings.TrimPrefix(msg, "### Error\n")
			return nil, fail(ErrTargetNotFound, "%s: %s", t, clip(msg, 300))
		}
		out[t] = nonce
	}
	return out, nil
}

// relay is the helper's secret_request connection.
type relay struct {
	conn    net.Conn
	r       *bufio.Reader
	id      string
	expires int64
}

func openRelay(ctx context.Context, home string, req protocol.SecretRequest) (*relay, error) {
	sock := protocol.SocketPath(home)
	if err := (&socket.Client{Socket: sock}).Require(ctx, protocol.CapSecretRelay); err != nil {
		return nil, fail(ErrRelay, "%v", err)
	}
	line, err := protocol.EncodeLine(protocol.OpSecretRequest, req)
	if err != nil {
		return nil, err
	}
	var d net.Dialer
	conn, err := d.DialContext(ctx, "unix", sock)
	if err != nil {
		return nil, fail(ErrRelay, "the engine service does not answer: %v", err)
	}
	r := &relay{conn: conn, r: bufio.NewReaderSize(conn, 64<<10)}
	if _, err := conn.Write(append(line, '\n')); err != nil {
		conn.Close()
		return nil, fail(ErrRelay, "%v", err)
	}
	_ = conn.SetReadDeadline(time.Now().Add(30 * time.Second))
	var first struct {
		Reply   string `json:"reply"`
		ID      string `json:"id"`
		Expires int64  `json:"expires_at"`
		Code    string `json:"code"`
		Message string `json:"message"`
	}
	if err := r.next(&first); err != nil {
		conn.Close()
		return nil, fail(ErrRelay, "%v", err)
	}
	if first.Reply != protocol.ReplySecretPending {
		conn.Close()
		return nil, fail(ErrRelay, "the engine service refused the request (%s): %s", first.Code, first.Message)
	}
	r.id, r.expires = first.ID, first.Expires
	return r, nil
}

func (r *relay) next(v any) error {
	line, err := r.r.ReadBytes('\n')
	if err != nil {
		return err
	}
	return json.Unmarshal(line, v)
}

// wait blocks until the user answers.
func (r *relay) wait(ctx context.Context, limit time.Duration) (*protocol.SealedSecret, error) {
	_ = r.conn.SetReadDeadline(time.Now().Add(limit))
	stop := context.AfterFunc(ctx, func() { r.conn.Close() })
	defer stop()
	var reply struct {
		Reply   string                 `json:"reply"`
		Sealed  *protocol.SealedSecret `json:"sealed"`
		Code    string                 `json:"code"`
		Message string                 `json:"message"`
	}
	if err := r.next(&reply); err != nil {
		if ctx.Err() != nil {
			return nil, fail(ErrCancelled, "stopped while waiting for the user")
		}
		return nil, fail(ErrRelay, "the engine service stopped answering: %v", err)
	}
	switch reply.Reply {
	case protocol.ReplySecretAnswer:
		return reply.Sealed, nil
	case protocol.ReplySecretDenied:
		return nil, fail(ErrDenied, "the user denied the request")
	}
	switch reply.Code {
	case protocol.SecretExpired:
		return nil, fail(ErrExpired, "the user did not answer in time")
	case protocol.SecretCancelled:
		return nil, fail(ErrCancelled, "%s", reply.Message)
	}
	return nil, fail(ErrRelay, "unexpected reply %q: %s", reply.Reply, reply.Message)
}

// result tells the engine service the outcome (for the Telegram prompt).
func (r *relay) result(outcome, detail string) {
	line, _ := json.Marshal(protocol.SecretResult{Result: outcome, Detail: detail})
	_ = r.conn.SetWriteDeadline(time.Now().Add(5 * time.Second))
	_, _ = r.conn.Write(append(line, '\n'))
}

func (r *relay) close() { r.conn.Close() }
