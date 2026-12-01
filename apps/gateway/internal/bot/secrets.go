package bot

import (
	"context"
	"encoding/json"
	"html"
	"log/slog"
	"strconv"
	"strings"
	"sync"
	"time"

	"github.com/tallesborges/zdx/apps/gateway/internal/conversation"
	"github.com/tallesborges/zdx/apps/gateway/internal/engine"
	"github.com/tallesborges/zdx/apps/shared/protocol"
	"github.com/tallesborges/zdx/apps/shared/telegram"
)

// SecretPrompts posts the secret relay's Telegram prompt: what the request
// is for and a Mini App button to it, never a value. Its outcome edits the
// prompt and removes the button. Events are presented in order, off the
// bridge loop.
type SecretPrompts struct {
	Telegram *telegram.Client
	// MiniAppBase is the Mini App link; "" means the bot has no Mini App,
	// so the prompt says the request cannot be answered here.
	MiniAppBase string
	Log         *slog.Logger
	// Now is the clock for the expiry text (default time.Now).
	Now func() time.Time

	mu      sync.Mutex
	pending []engine.Event
	running bool
	sent    map[string]sentPrompt
	wg      sync.WaitGroup
}

type sentPrompt struct {
	chat, message int64
}

// secretQueue bounds the events waiting to be presented.
const secretQueue = 64

// Dispatch takes one renderer event; it ignores all but the secret relay's.
// A goroutine presents the waiting events in order and ends when none is
// left.
func (p *SecretPrompts) Dispatch(ctx context.Context, ev engine.Event) {
	if ev.Type != engine.EventSecretRequested && ev.Type != engine.EventSecretSettled {
		return
	}
	p.mu.Lock()
	defer p.mu.Unlock()
	if len(p.pending) >= secretQueue {
		p.log().Warn("dropped a secret relay event: too many waiting", "type", ev.Type)
		return
	}
	if p.sent == nil {
		p.sent = map[string]sentPrompt{}
	}
	p.pending = append(p.pending, ev)
	if !p.running {
		p.running = true
		p.wg.Add(1)
		go p.run(ctx)
	}
}

// Busy reports events still being presented.
func (p *SecretPrompts) Busy() bool {
	p.mu.Lock()
	defer p.mu.Unlock()
	return p.running
}

// Wait blocks until the waiting events are presented.
func (p *SecretPrompts) Wait() { p.wg.Wait() }

func (p *SecretPrompts) run(ctx context.Context) {
	defer p.wg.Done()
	for {
		p.mu.Lock()
		if len(p.pending) == 0 {
			p.running = false
			p.mu.Unlock()
			return
		}
		ev := p.pending[0]
		p.pending = p.pending[1:]
		p.mu.Unlock()
		p.present(ctx, ev)
	}
}

func (p *SecretPrompts) log() *slog.Logger {
	if p.Log != nil {
		return p.Log
	}
	return slog.Default()
}

func (p *SecretPrompts) present(ctx context.Context, ev engine.Event) {
	route, ok := secretRoute(ev)
	if !ok {
		p.log().Warn("secret relay event without a Telegram route", "thread", ev.ThreadID)
		return
	}
	switch ev.Type {
	case engine.EventSecretRequested:
		var d protocol.SecretDescriptor
		if json.Unmarshal(ev.Secret, &d) != nil || !protocol.ValidSecretID(d.ID) {
			p.log().Warn("secret_requested without a valid descriptor", "thread", ev.ThreadID)
			return
		}
		now := time.Now
		if p.Now != nil {
			now = p.Now
		}
		text, markup := SecretPromptText(d, p.MiniAppBase, now())
		msg, err := p.Telegram.SendText(ctx, telegram.TextSend{ChatID: route.Chat, MessageThreadID: route.Topic, Text: text, ReplyMarkup: markup, DisablePreview: true})
		if err != nil {
			p.log().Warn("could not post the secret request", "id", d.ID, "err", err)
			return
		}
		p.mu.Lock()
		p.sent[d.ID] = sentPrompt{chat: route.Chat, message: msg.ID}
		p.mu.Unlock()
	case engine.EventSecretSettled:
		var s protocol.SecretSettled
		if json.Unmarshal(ev.Secret, &s) != nil {
			return
		}
		p.mu.Lock()
		sent, ok := p.sent[s.ID]
		delete(p.sent, s.ID)
		p.mu.Unlock()
		if !ok {
			return
		}
		if err := p.Telegram.EditMessageText(ctx, sent.chat, sent.message, SecretOutcomeText(s), telegram.EmptyKeyboard()); err != nil {
			p.log().Warn("could not update the secret request", "id", s.ID, "err", err)
		}
	}
}

func secretRoute(ev engine.Event) (conversation.Route, bool) {
	if ev.Route != nil {
		return conversation.Route{Chat: ev.Route.Chat, Topic: ev.Route.Topic}, true
	}
	return conversation.Parse(ev.ThreadID)
}

var secretKindNames = map[string]string{
	protocol.SecretPassword:   "password",
	protocol.SecretOTP:        "one-time code",
	protocol.SecretPIN:        "PIN",
	protocol.SecretCardNumber: "card number",
	protocol.SecretCardCVV:    "card security code",
	protocol.SecretCardExpiry: "card expiry",
}

// SecretPromptText is the prompt for a request: the origin and what kinds
// of values it asks for. Page text (labels, title) stays in the Mini App,
// where it is marked as coming from the page.
func SecretPromptText(d protocol.SecretDescriptor, miniAppBase string, now time.Time) (string, *telegram.InlineKeyboardMarkup) {
	var kinds []string
	for _, f := range d.Fields {
		name := secretKindNames[f.Kind]
		if name == "" {
			name = f.Kind
		}
		kinds = append(kinds, name)
	}
	minutes := int(time.Unix(d.ExpiresAt, 0).Sub(now).Round(time.Minute) / time.Minute)
	if minutes < 1 {
		minutes = 1
	}
	text := "🔐 <b>Secret needed</b> for <b>" + html.EscapeString(d.Origin) + "</b>\n" +
		"Asks for: " + html.EscapeString(strings.Join(kinds, ", ")) + "\n" +
		"Expires in about " + strconv.Itoa(minutes) + " min. Check the site in the form before you type."
	if miniAppBase == "" {
		return text + "\n\nThe Mini App is not enabled for this bot, so this request cannot be answered here.", nil
	}
	markup := &telegram.InlineKeyboardMarkup{InlineKeyboard: [][]telegram.InlineKeyboardButton{{telegram.URLButton("🔐 Enter securely", miniAppBase+"?startapp="+d.ID)}}}
	return text, markup
}

// SecretOutcomeText replaces the prompt once the request is settled.
func SecretOutcomeText(s protocol.SecretSettled) string {
	origin := "<b>" + html.EscapeString(s.Origin) + "</b>"
	switch s.Outcome {
	case protocol.SecretFilled:
		return "✅ Secret used on " + origin
	case protocol.SecretDenied:
		return "🚫 Secret request for " + origin + " denied"
	case protocol.SecretExpired:
		return "⌛ Secret request for " + origin + " expired"
	case protocol.SecretCancelled:
		return "✖️ Secret request for " + origin + " cancelled" + detailText(s.Detail)
	}
	return "⚠️ Secret request for " + origin + " failed" + detailText(s.Detail)
}

func detailText(detail string) string {
	if detail == "" {
		return ""
	}
	return ": " + html.EscapeString(detail)
}
