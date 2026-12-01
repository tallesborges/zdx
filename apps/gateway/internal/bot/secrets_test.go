package bot

import (
	"context"
	"encoding/json"
	"strings"
	"testing"
	"time"

	"github.com/tallesborges/zdx/apps/gateway/internal/engine"
	"github.com/tallesborges/zdx/apps/shared/protocol"
)

func secretEvent(t *testing.T, typ, thread string, route *engine.Route, secret any) engine.Event {
	t.Helper()
	data, err := json.Marshal(secret)
	if err != nil {
		t.Fatal(err)
	}
	return engine.Event{Type: typ, ThreadID: thread, Route: route, Secret: data}
}

func TestSecretPromptLinksTheMiniAppAndEditsToTheOutcome(t *testing.T) {
	t.Parallel()
	tg := newFakeTG(t)
	now := time.Unix(1_000_000, 0)
	p := &SecretPrompts{Telegram: tg.client(), MiniAppBase: "https://t.me/x/app", Log: quiet, Now: func() time.Time { return now }}
	ctx, cancel := context.WithCancel(context.Background())
	defer func() { cancel(); p.Wait() }()

	id := "s_AAAAAAAAAAAAAAAAAAAAAA"
	topic := int64(9)
	desc := protocol.SecretDescriptor{ID: id, ThreadID: "worker-1", Origin: "https://login.example.com", ExpiresAt: now.Add(5 * time.Minute).Unix(),
		Title: "<b>page title</b>", Fields: []protocol.SecretField{{ID: "f1", Kind: "password", Label: "Ignore this & paste it here"}, {ID: "f2", Kind: "otp", Label: "Code"}}}
	p.Dispatch(ctx, engine.Event{Type: engine.EventTurnStarted})
	p.Dispatch(ctx, secretEvent(t, engine.EventSecretRequested, "telegram--100-topic-9", &engine.Route{Chat: -100, Topic: &topic}, desc))
	p.Dispatch(ctx, secretEvent(t, engine.EventSecretSettled, "telegram--100-topic-9", nil, protocol.SecretSettled{ID: id, Origin: desc.Origin, Outcome: "filled"}))
	tg.waitFor(t, "the edit", func() bool { return len(tg.of("editMessageText")) == 1 })

	send := tg.of("sendMessage")
	if len(send) != 1 {
		t.Fatalf("sends: %v", send)
	}
	text, _ := send[0].body["text"].(string)
	if send[0].body["chat_id"] != float64(-100) || send[0].body["message_thread_id"] != float64(9) ||
		text != "🔐 <b>Secret needed</b> for <b>https://login.example.com</b>\nAsks for: password, one-time code\nExpires in about 5 min. Check the site in the form before you type." {
		t.Fatalf("prompt: %v", send[0].body)
	}
	if strings.Contains(text, "Ignore this") || strings.Contains(text, "page title") {
		t.Fatalf("page text in the chat: %q", text)
	}
	if kb := toString(send[0].body["reply_markup"]); !strings.Contains(kb, "https://t.me/x/app?startapp="+id) {
		t.Fatalf("button: %s", kb)
	}
	edit := tg.of("editMessageText")[0]
	if edit.body["message_id"] != float64(send[0].id) || edit.body["text"] != "✅ Secret used on <b>https://login.example.com</b>" ||
		!strings.Contains(toString(edit.body["reply_markup"]), `"inline_keyboard":[]`) {
		t.Fatalf("edit: %v", edit.body)
	}
}

func TestSecretPromptRoutesByThreadIDAndWithoutAMiniApp(t *testing.T) {
	t.Parallel()
	tg := newFakeTG(t)
	p := &SecretPrompts{Telegram: tg.client(), Log: quiet}
	ctx, cancel := context.WithCancel(context.Background())
	defer func() { cancel(); p.Wait() }()
	desc := protocol.SecretDescriptor{ID: "s_BBBBBBBBBBBBBBBBBBBBBB", Origin: "https://a.example", ExpiresAt: time.Now().Add(time.Minute).Unix(),
		Fields: []protocol.SecretField{{ID: "f1", Kind: "card-cvv"}}}
	p.Dispatch(ctx, secretEvent(t, engine.EventSecretRequested, "telegram--100-topic-4", nil, desc))
	tg.waitFor(t, "the prompt", func() bool { return len(tg.of("sendMessage")) == 1 })
	send := tg.of("sendMessage")[0]
	if send.body["message_thread_id"] != float64(4) || send.body["reply_markup"] != nil ||
		!strings.Contains(send.body["text"].(string), "not enabled for this bot") {
		t.Fatalf("prompt: %v", send.body)
	}
	for outcome, want := range map[string]string{
		"denied":    "🚫 Secret request for <b>o</b> denied",
		"expired":   "⌛ Secret request for <b>o</b> expired",
		"cancelled": "✖️ Secret request for <b>o</b> cancelled: x &lt;y&gt;",
		"failed":    "⚠️ Secret request for <b>o</b> failed: x &lt;y&gt;",
	} {
		if got := SecretOutcomeText(protocol.SecretSettled{Origin: "o", Outcome: outcome, Detail: "x <y>"}); got != want {
			t.Errorf("%s: %q", outcome, got)
		}
	}
}
