package cli

import (
	"bytes"
	"context"
	"encoding/json"
	"io"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"runtime"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/tallesborges/zdx/apps/shared/sandbox"
	"github.com/tallesborges/zdx/apps/shared/telegram"
)

func TestMain(m *testing.M) { os.Exit(sandbox.Main(m.Run)) }

const testToken = "123456:SECRET-test-token"

type fakeClock struct {
	mu  sync.Mutex
	now time.Time
}

func (c *fakeClock) Now() time.Time {
	c.mu.Lock()
	defer c.mu.Unlock()
	return c.now
}

func (c *fakeClock) Sleep(ctx context.Context, d time.Duration) error {
	if err := ctx.Err(); err != nil {
		return err
	}
	c.mu.Lock()
	c.now = c.now.Add(d)
	c.mu.Unlock()
	return nil
}

type seen struct {
	method string
	body   map[string]any
}

// fakeTelegram answers queued bodies in order, then a generic success.
type fakeTelegram struct {
	srv     *httptest.Server
	mu      sync.Mutex
	calls   []seen
	answers []string
}

func newFakeTelegram(t *testing.T, answers ...string) *fakeTelegram {
	f := &fakeTelegram{answers: answers}
	f.srv = httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		method := strings.TrimPrefix(r.URL.Path, "/bot"+testToken+"/")
		body := map[string]any{}
		if strings.HasPrefix(r.Header.Get("Content-Type"), "multipart/") {
			if err := r.ParseMultipartForm(1 << 20); err == nil {
				for k, v := range r.MultipartForm.Value {
					body[k] = v[0]
				}
				for k, fh := range r.MultipartForm.File {
					body[k] = fh[0].Filename
				}
			}
		} else {
			raw, _ := io.ReadAll(r.Body)
			_ = json.Unmarshal(raw, &body)
		}
		f.mu.Lock()
		f.calls = append(f.calls, seen{method, body})
		answer := `{"ok":true,"result":{"message_id":42,"chat":{"id":-1001234567890,"type":"supergroup"},"date":1}}`
		if len(f.answers) > 0 {
			answer, f.answers = f.answers[0], f.answers[1:]
		}
		f.mu.Unlock()
		io.WriteString(w, answer)
	}))
	t.Cleanup(f.srv.Close)
	return f
}

func (f *fakeTelegram) seen() []seen {
	f.mu.Lock()
	defer f.mu.Unlock()
	return append([]seen(nil), f.calls...)
}

const chat = int64(-1001234567890)

// call runs one command against f and returns the exit code, the reply, and
// stderr.
func call(t *testing.T, f *fakeTelegram, command string, req map[string]any) (int, map[string]any, string) {
	t.Helper()
	if _, ok := req["protocol"]; !ok {
		req["protocol"] = Protocol
	}
	line, _ := json.Marshal(req)
	var stdout, stderr bytes.Buffer
	opts := telegram.Options{BaseURL: f.srv.URL, Clock: &fakeClock{now: time.Unix(1_700_000_000, 0)}}
	code := run([]string{command}, bytes.NewReader(line), &stdout, &stderr, testToken, opts)
	var reply map[string]any
	if err := json.Unmarshal(stdout.Bytes(), &reply); err != nil {
		t.Fatalf("reply %q: %v (stderr %q)", stdout.String(), err, stderr.String())
	}
	if reply["protocol"] != float64(Protocol) {
		t.Fatalf("reply without protocol: %v", reply)
	}
	return code, reply, stderr.String()
}

func errorOf(reply map[string]any) (class, message string) {
	e, _ := reply["error"].(map[string]any)
	class, _ = e["class"].(string)
	message, _ = e["message"].(string)
	return
}

func TestSendMessageReturnsTheTopicReceiptAndLogsAsOutbound(t *testing.T) {
	f := newFakeTelegram(t, `{"ok":true,"result":{"message_id":4242,"message_thread_id":17,"is_topic_message":true,"chat":{"id":-1001234567890}}}`)
	code, reply, stderr := call(t, f, "send-message", map[string]any{"chat_id": chat, "message_thread_id": 17, "text": "  hello  "})
	if code != 0 {
		t.Fatalf("code %d: %v", code, reply)
	}
	want := map[string]any{"protocol": float64(Protocol), "chat_id": float64(chat), "message_thread_id": float64(17), "message_id": float64(4242), "url": "https://t.me/c/1234567890/17/4242"}
	for k, v := range want {
		if reply[k] != v {
			t.Fatalf("%s: got %v, want %v (%v)", k, reply[k], v, reply)
		}
	}
	calls := f.seen()
	if len(calls) != 1 || calls[0].method != "sendMessage" || calls[0].body["text"] != "hello" ||
		calls[0].body["parse_mode"] != "HTML" || calls[0].body["message_thread_id"] != float64(17) {
		t.Fatalf("unexpected request: %+v", calls)
	}
	if !strings.Contains(stderr, `msg="Telegram call"`) || !strings.Contains(stderr, "client=outbound") ||
		!strings.Contains(stderr, "bot=123456") || strings.Contains(stderr, "SECRET") || strings.Contains(stderr, "hello") {
		t.Fatalf("log line: %q", stderr)
	}
}

func TestSendMessageSendsTheRequestedModeRawWithoutFallback(t *testing.T) {
	for _, c := range []struct {
		mode string
		want any
	}{{"plain", nil}, {"markdown", "Markdown"}, {"MarkdownV2", "MarkdownV2"}, {"", "HTML"}} {
		f := newFakeTelegram(t)
		if code, reply, _ := call(t, f, "send-message", map[string]any{"chat_id": chat, "text": "<b>x", "parse_mode": c.mode}); code != 0 {
			t.Fatalf("%q: %v", c.mode, reply)
		}
		if got := f.seen()[0].body["parse_mode"]; got != c.want {
			t.Fatalf("%q: parse_mode %v, want %v", c.mode, got, c.want)
		}
	}

	f := newFakeTelegram(t, `{"ok":false,"error_code":400,"description":"Bad Request: can't parse entities: unclosed tag"}`)
	code, reply, _ := call(t, f, "send-message", map[string]any{"chat_id": chat, "text": "<b>x"})
	if class, message := errorOf(reply); code != 1 || class != "rejected" || !strings.Contains(message, "can't parse entities") {
		t.Fatalf("code %d reply %v", code, reply)
	}
	if n := len(f.seen()); n != 1 {
		t.Fatalf("an HTML refusal is returned, not repaired or resent: %d requests", n)
	}
}

func TestAReplyThreadIsNotATopic(t *testing.T) {
	f := newFakeTelegram(t, `{"ok":true,"result":{"message_id":8,"message_thread_id":3,"chat":{"id":-1001234567890}}}`)
	_, reply, _ := call(t, f, "send-message", map[string]any{"chat_id": chat, "text": "hi"})
	if reply["message_thread_id"] != nil || reply["url"] != "https://t.me/c/1234567890/8" {
		t.Fatalf("reply %v", reply)
	}
}

func TestAnAnswerWithoutMessageIDIsUnknownNotAnInventedID(t *testing.T) {
	for _, answer := range []string{`{"ok":true,"result":true}`, `{"ok":true,"result":{}}`} {
		f := newFakeTelegram(t, answer)
		code, reply, _ := call(t, f, "send-message", map[string]any{"chat_id": chat, "text": "hi"})
		if class, _ := errorOf(reply); code != 1 || class != "unknown" || reply["message_id"] != nil {
			t.Fatalf("%s: code %d reply %v", answer, code, reply)
		}
	}
}

func TestFloodRefusalsAreRetriedAndAmbiguousSendsAreNot(t *testing.T) {
	f := newFakeTelegram(t, `{"ok":false,"error_code":429,"description":"Too Many Requests","parameters":{"retry_after":3}}`)
	code, reply, stderr := call(t, f, "send-message", map[string]any{"chat_id": chat, "text": "hi"})
	if code != 0 || reply["message_id"] != float64(42) || len(f.seen()) != 2 {
		t.Fatalf("code %d reply %v, %d requests", code, reply, len(f.seen()))
	}
	if !strings.Contains(stderr, "outcome=flood_wait") || !strings.Contains(stderr, "attempt=2") {
		t.Fatalf("both attempts are logged: %q", stderr)
	}

	f = newFakeTelegram(t, `<html>bad gateway</html>`)
	code, reply, _ = call(t, f, "send-message", map[string]any{"chat_id": chat, "text": "hi"})
	if class, message := errorOf(reply); code != 1 || class != "unknown" || !strings.Contains(message, "may have been delivered") {
		t.Fatalf("code %d reply %v", code, reply)
	}
	if n := len(f.seen()); n != 1 {
		t.Fatalf("an ambiguous send is never repeated: %d requests", n)
	}
}

func TestSendDocumentSendsAPlainCaption(t *testing.T) {
	path := filepath.Join(t.TempDir(), "report.txt")
	if err := os.WriteFile(path, []byte("report body"), 0o600); err != nil {
		t.Fatal(err)
	}
	f := newFakeTelegram(t, `{"ok":false,"error_code":400,"description":"Bad Request: can't parse entities: x"}`)
	code, reply, _ := call(t, f, "send-document", map[string]any{"chat_id": chat, "path": path, "caption": " <b>cap "})
	if class, _ := errorOf(reply); code != 1 || class != "rejected" {
		t.Fatalf("code %d reply %v", code, reply)
	}
	calls := f.seen()
	if len(calls) != 1 || calls[0].body["caption"] != "<b>cap" || calls[0].body["document"] != "report.txt" {
		t.Fatalf("one plain-caption request: %+v", calls)
	}
	if _, ok := calls[0].body["parse_mode"]; ok {
		t.Fatalf("a caption goes without parse_mode: %v", calls[0].body)
	}

	f = newFakeTelegram(t)
	code, reply, _ = call(t, f, "send-document", map[string]any{"chat_id": chat, "message_thread_id": 5, "path": path})
	if code != 0 || reply["message_id"] != float64(42) || reply["url"] != "https://t.me/c/1234567890/42" {
		t.Fatalf("code %d reply %v", code, reply)
	}
	if body := f.seen()[0].body; body["message_thread_id"] != "5" || body["caption"] != nil {
		t.Fatalf("request %v", body)
	}
}

// "silent" maps to disable_notification on both send types; without it the
// request carries no disable_notification at all, as before.
func TestSilentSendsDisableTheNotification(t *testing.T) {
	path := filepath.Join(t.TempDir(), "report.txt")
	if err := os.WriteFile(path, []byte("report body"), 0o600); err != nil {
		t.Fatal(err)
	}
	cases := []struct {
		command string
		req     map[string]any
		want    any
	}{
		{"send-message", map[string]any{"chat_id": chat, "message_thread_id": 17, "text": "hi", "silent": true}, true},
		{"send-message", map[string]any{"chat_id": chat, "message_thread_id": 17, "text": "hi", "silent": false}, nil},
		{"send-message", map[string]any{"chat_id": chat, "message_thread_id": 17, "text": "hi"}, nil},
		{"send-document", map[string]any{"chat_id": chat, "message_thread_id": 17, "path": path, "caption": "cap", "silent": true}, "true"},
		{"send-document", map[string]any{"chat_id": chat, "message_thread_id": 17, "path": path, "caption": "cap", "silent": false}, nil},
		{"send-document", map[string]any{"chat_id": chat, "message_thread_id": 17, "path": path, "caption": "cap"}, nil},
	}
	for _, c := range cases {
		f := newFakeTelegram(t, `{"ok":true,"result":{"message_id":4242,"message_thread_id":17,"is_topic_message":true,"chat":{"id":-1001234567890}}}`)
		code, reply, _ := call(t, f, c.command, c.req)
		if code != 0 || reply["message_id"] != float64(4242) || reply["url"] != "https://t.me/c/1234567890/17/4242" {
			t.Fatalf("%s %v: code %d reply %v", c.command, c.req, code, reply)
		}
		calls := f.seen()
		if len(calls) != 1 {
			t.Fatalf("%s %v: %d requests", c.command, c.req, len(calls))
		}
		body := calls[0].body
		got, present := body["disable_notification"]
		if c.want == nil && present || c.want != nil && got != c.want {
			t.Errorf("%s %v: disable_notification %v (present %v), want %v; body %v", c.command, c.req, got, present, c.want, body)
		}
		if topic := body["message_thread_id"]; topic != float64(17) && topic != "17" {
			t.Errorf("%s %v: the topic is kept: %v", c.command, c.req, body)
		}
	}
}

func TestOldProtocolRequestsAreRefusedBeforeSending(t *testing.T) {
	f := newFakeTelegram(t)
	code, reply, _ := call(t, f, "send-message", map[string]any{"protocol": 1, "chat_id": chat, "text": "x", "silent": true})
	if class, message := errorOf(reply); code != 2 || class != "invalid" || !strings.Contains(message, "protocol 1") {
		t.Fatalf("code %d reply %v", code, reply)
	}
	if len(f.seen()) != 0 {
		t.Fatal("no request may be made")
	}
}

// post renders Markdown with the bot's converter (strict: raw HTML is shown
// as written) and sends it once as HTML, in the requested topic, with or
// without sound. Synthetic advisor-style text.
func TestPostSendsRenderedMarkdownOnce(t *testing.T) {
	source := "**Renew the example permit before Friday.** The form closes then.\n\n" +
		"- **Evidence:** office page, Dec 12\n- **Prepared:** filled draft\n- **Your call:** submit it\n\n" +
		"Line one\nline two\n\nRaw <b>tag</b> & <script>x</script> stays text. See [form](https://example.test/a?b=1&c=2)."
	want := "<b>Renew the example permit before Friday.</b> The form closes then.\n\n" +
		"- <b>Evidence:</b> office page, Dec 12\n- <b>Prepared:</b> filled draft\n- <b>Your call:</b> submit it\n\n" +
		"Line one line two\n\nRaw &lt;b&gt;tag&lt;/b&gt; &amp; &lt;script&gt;x&lt;/script&gt; stays text. See <a href=\"https://example.test/a?b=1&amp;c=2\">form</a>."
	for _, silent := range []bool{true, false} {
		f := newFakeTelegram(t, `{"ok":true,"result":{"message_id":4242,"message_thread_id":17,"is_topic_message":true,"chat":{"id":-1001234567890}}}`)
		code, reply, stderr := call(t, f, "post", map[string]any{"chat_id": chat, "message_thread_id": 17, "text": "\n" + source + "\n", "silent": silent})
		if code != 0 || reply["message_id"] != float64(4242) || reply["message_thread_id"] != float64(17) || reply["url"] != "https://t.me/c/1234567890/17/4242" {
			t.Fatalf("silent %v: code %d reply %v", silent, code, reply)
		}
		calls := f.seen()
		if len(calls) != 1 || calls[0].method != "sendMessage" {
			t.Fatalf("silent %v: one sendMessage: %+v", silent, calls)
		}
		body := calls[0].body
		if body["text"] != want || body["parse_mode"] != "HTML" || body["message_thread_id"] != float64(17) {
			t.Fatalf("silent %v: body %v\nwant text %q", silent, body, want)
		}
		if got, present := body["disable_notification"]; silent != present || silent && got != true {
			t.Fatalf("silent %v: disable_notification %v (present %v)", silent, got, present)
		}
		if strings.Contains(stderr, "Evidence") || strings.Contains(stderr, "SECRET") {
			t.Fatalf("the log line carries no text or token: %q", stderr)
		}
	}
}

// The limit is what Telegram shows, not the Markdown source; nothing that
// does not fit, shows nothing, or names a parse mode is sent.
func TestPostChecksTheRenderedText(t *testing.T) {
	longLink := "[label](https://example.test/" + strings.Repeat("a", 5000) + ")"
	fits := []string{
		longLink,
		strings.Repeat("😀", 2048),
		"**" + strings.Repeat("b", maxMessageChars) + "**",
	}
	for _, text := range fits {
		f := newFakeTelegram(t)
		if code, reply, _ := call(t, f, "post", map[string]any{"chat_id": chat, "text": text}); code != 0 || len(f.seen()) != 1 {
			t.Errorf("%.40q: code %d reply %v", text, code, reply)
		}
	}
	refused := []struct {
		req  map[string]any
		want string
	}{
		{map[string]any{"chat_id": chat, "text": " \n"}, "text must not be empty"},
		{map[string]any{"chat_id": chat, "text": "![](image.png)"}, "text shows nothing once formatted"},
		{map[string]any{"chat_id": chat, "text": "[](https://example.test)"}, "text shows nothing once formatted"},
		{map[string]any{"chat_id": chat, "text": "hi", "parse_mode": "html"}, "post takes Markdown and has no parse mode"},
		{map[string]any{"chat_id": chat, "text": strings.Repeat("😀", 2049)}, "message is 4098 characters once formatted"},
		{map[string]any{"chat_id": chat, "text": "**" + strings.Repeat("b", maxMessageChars+1) + "**"}, "message is 4097 characters once formatted"},
	}
	for _, c := range refused {
		f := newFakeTelegram(t)
		code, reply, _ := call(t, f, "post", c.req)
		if class, message := errorOf(reply); code != 2 || class != "invalid" || !strings.Contains(message, c.want) {
			t.Errorf("%v: code %d reply %v", c.req, code, reply)
		}
		if len(f.seen()) != 0 {
			t.Errorf("%v: no request may be made", c.req)
		}
	}
}

// An escaped character counts once, as Telegram counts it after entities
// parsing, and an emoji twice (UTF-16): a post of exactly 4096 such
// characters is sent as is, one more is refused before any request.
func TestPostCountsEscapedCharactersOnce(t *testing.T) {
	emoji := strings.Repeat("😀", 2047)
	fits := []struct{ text, body string }{
		{strings.Repeat("&", maxMessageChars), strings.Repeat("&amp;", maxMessageChars)},
		{strings.Repeat("<>", maxMessageChars/2), strings.Repeat("&lt;&gt;", maxMessageChars/2)},
		{emoji + "&<", emoji + "&amp;&lt;"},
	}
	for _, c := range fits {
		f := newFakeTelegram(t)
		code, reply, _ := call(t, f, "post", map[string]any{"chat_id": chat, "text": c.text})
		calls := f.seen()
		if code != 0 || len(calls) != 1 || calls[0].body["text"] != c.body || calls[0].body["parse_mode"] != "HTML" {
			t.Errorf("%.24q: code %d reply %v, %d requests", c.text, code, reply, len(calls))
		}
	}
	for _, text := range []string{
		strings.Repeat("&", maxMessageChars+1),
		strings.Repeat("<>", maxMessageChars/2) + ">",
		emoji + "&<>",
	} {
		f := newFakeTelegram(t)
		code, reply, _ := call(t, f, "post", map[string]any{"chat_id": chat, "text": text})
		if class, message := errorOf(reply); code != 2 || class != "invalid" || !strings.Contains(message, "message is 4097 characters once formatted") {
			t.Errorf("%.24q: code %d reply %v", text, code, reply)
		}
		if len(f.seen()) != 0 {
			t.Errorf("%.24q: no request may be made", text)
		}
	}
}

// post shares send-message's delivery: a flood refusal is retried with the
// same body, an ambiguous answer or a refusal is never sent again, and an
// HTML refusal is not repaired or resent as plain text.
func TestPostRetriesOnlyFloodRefusals(t *testing.T) {
	f := newFakeTelegram(t, `{"ok":false,"error_code":429,"description":"Too Many Requests","parameters":{"retry_after":3}}`)
	code, reply, _ := call(t, f, "post", map[string]any{"chat_id": chat, "text": "**hi**", "silent": true})
	calls := f.seen()
	if code != 0 || reply["message_id"] != float64(42) || len(calls) != 2 {
		t.Fatalf("code %d reply %v, %d requests", code, reply, len(calls))
	}
	for _, c := range calls {
		if c.body["text"] != "<b>hi</b>" || c.body["disable_notification"] != true {
			t.Fatalf("the retry sends the same message: %v", c.body)
		}
	}
	for _, answer := range []string{`<html>bad gateway</html>`, `{"ok":true,"result":true}`, `{"ok":false,"error_code":400,"description":"Bad Request: can't parse entities: x"}`} {
		f := newFakeTelegram(t, answer)
		code, reply, _ := call(t, f, "post", map[string]any{"chat_id": chat, "text": "hi"})
		if code != 1 || reply["message_id"] != nil || len(f.seen()) != 1 {
			t.Fatalf("%s: code %d reply %v, %d requests", answer, code, reply, len(f.seen()))
		}
	}
}

// Over the limit: refused from the file size alone, before the file is read
// (it is unreadable) and before any request, as not sent.
func TestOversizedDocumentsAreRefusedBeforeReadingOrSending(t *testing.T) {
	if runtime.GOOS == "windows" {
		t.Skip("permissions")
	}
	path := filepath.Join(t.TempDir(), "big.bin")
	file, err := os.Create(path)
	if err != nil {
		t.Fatal(err)
	}
	if err := file.Truncate(telegram.MaxDocumentBytes + 1); err != nil {
		t.Fatal(err)
	}
	file.Close()
	if err := os.Chmod(path, 0); err != nil {
		t.Fatal(err)
	}
	f := newFakeTelegram(t)
	code, reply, _ := call(t, f, "send-document", map[string]any{"chat_id": chat, "path": path})
	if class, message := errorOf(reply); code != 1 || class != "not_sent" || !strings.Contains(message, "exceeds Telegram limit") {
		t.Fatalf("code %d reply %v", code, reply)
	}
	if len(f.seen()) != 0 {
		t.Fatal("no request may be made")
	}
}

func TestCreateTopicReturnsTheTopicID(t *testing.T) {
	f := newFakeTelegram(t, `{"ok":true,"result":{"message_thread_id":77,"name":"Trip"}}`)
	code, reply, _ := call(t, f, "create-topic", map[string]any{"chat_id": chat, "name": " Trip "})
	if code != 0 || reply["message_thread_id"] != float64(77) || reply["chat_id"] != float64(chat) {
		t.Fatalf("code %d reply %v", code, reply)
	}
	if body := f.seen()[0].body; body["name"] != "Trip" {
		t.Fatalf("request %v", body)
	}
}

func TestInvalidRequestsSendNothing(t *testing.T) {
	long := strings.Repeat("é", maxMessageChars+1)
	cases := []struct {
		command string
		req     map[string]any
		want    string
	}{
		{"send-message", map[string]any{"chat_id": chat, "text": " \n"}, "text must not be empty"},
		{"send-message", map[string]any{"chat_id": chat, "text": long}, "message is 4097 characters"},
		{"send-message", map[string]any{"chat_id": chat, "text": "x", "parse_mode": "rst"}, "invalid parse mode: rst"},
		{"send-message", map[string]any{"text": "x"}, "chat_id is required"},
		{"send-message", map[string]any{"protocol": 9, "chat_id": chat, "text": "x"}, "protocol 9"},
		{"send-document", map[string]any{"chat_id": chat}, "path must not be empty"},
		{"send-document", map[string]any{"chat_id": chat, "path": "/x", "caption": strings.Repeat("a", maxCaptionChars+1)}, "caption is 1025 characters"},
		{"create-topic", map[string]any{"chat_id": chat, "name": " "}, "topic name must not be empty"},
		{"create-topic", map[string]any{"chat_id": chat, "name": "Trip", "silent": true}, "create-topic cannot be silent"},
		{"delete-chat", map[string]any{"chat_id": chat}, "unknown command"},
	}
	for _, c := range cases {
		f := newFakeTelegram(t)
		code, reply, _ := call(t, f, c.command, c.req)
		if class, message := errorOf(reply); code != 2 || class != "invalid" || !strings.Contains(message, c.want) {
			t.Errorf("%s %v: code %d reply %v", c.command, c.req, code, reply)
		}
		if len(f.seen()) != 0 {
			t.Errorf("%s %v: no request may be made", c.command, c.req)
		}
	}

	var stdout, stderr bytes.Buffer
	code := run([]string{"send-message"}, strings.NewReader(`{"protocol":2,"chat_id":1,"text":"x"}`), &stdout, &stderr, " ", telegram.Options{})
	if !strings.Contains(stdout.String(), "Telegram bot token is required") || code != 2 {
		t.Fatalf("a missing token: code %d %q", code, stdout.String())
	}
}

func TestMessageLinks(t *testing.T) {
	topic := int64(17)
	cases := []struct {
		chat  int64
		topic *int64
		id    int64
		want  string
	}{
		{-1001234567890, &topic, 4242, "https://t.me/c/1234567890/17/4242"},
		{-1001234567890, nil, 4242, "https://t.me/c/1234567890/4242"},
		{123456, &topic, 4242, ""},
		{-4242, nil, 7, ""},
	}
	for _, c := range cases {
		if got, _ := messageLink(c.chat, c.topic, c.id); got != c.want {
			t.Errorf("%d/%v/%d: got %q, want %q", c.chat, c.topic, c.id, got, c.want)
		}
	}
}
