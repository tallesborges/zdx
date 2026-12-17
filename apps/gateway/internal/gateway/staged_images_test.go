package gateway

import (
	"encoding/json"
	"fmt"
	"path/filepath"
	"strings"
	"testing"

	"github.com/tallesborges/zdx/apps/gateway/internal/bot"
	"github.com/tallesborges/zdx/apps/gateway/internal/commands"
	"github.com/tallesborges/zdx/apps/shared/telegram"
)

// stagedImagesService is a fake engine service for the staged commands:
// prepare_image answers inline copies named after their file, and
// compose_user_text words a message as Rust does (the text, then one line per
// saved image).
func stagedImagesService(t *testing.T) (func(op string) []map[string]any, *Deps) {
	eng, requests := helperService(t, ServiceCapabilities, func(req map[string]any) string {
		reply := func(v map[string]any) string { b, _ := json.Marshal(v); return string(b) }
		switch req["op"] {
		case "resolve_thread":
			id := "source"
			if topic, _ := req["topic_id"].(float64); topic != 5 {
				id = fmt.Sprintf("telegram--100-topic-%d", int64(topic))
			}
			return reply(map[string]any{"reply": "thread_route", "effective_thread_id": id, "kind": "ordinary"})
		case "prepare_image":
			name := filepath.Base(req["path"].(string))
			return reply(map[string]any{"reply": "prepared_image", "delivery": map[string]any{"type": "inline"}, "image": map[string]any{"mime_type": "image/jpeg", "data": "IMG:" + name}})
		case "compose_user_text":
			var parts []string
			if text, ok := req["text"].(string); ok {
				parts = append(parts, text)
			}
			images, _ := req["images"].([]any)
			for _, image := range images {
				parts = append(parts, "Image attachment saved at "+image.(map[string]any)["path"].(string)+".")
			}
			return reply(map[string]any{"reply": "text", "text": strings.Join(parts, "\n\n")})
		case "generate":
			return reply(map[string]any{"reply": "generated", "text": "GENERATED-" + req["kind"].(string)})
		case "btw_seed":
			return reply(map[string]any{"reply": "text", "text": "BTW-SEED\n\n" + req["question"].(string)})
		case "topic_start":
			return `{"reply":"topic_start","label":"default"}`
		case "update_thread":
			return `{"reply":"thread_updated","thread_id":"x"}`
		case "submit":
			return reply(map[string]any{"reply": "submitted", "thread_id": req["thread_id"], "input_id": 1, "in_turn": true})
		}
		return `{"reply":"error","message":"unexpected"}`
	})
	byOp := func(op string) []map[string]any {
		var out []map[string]any
		for _, r := range requests() {
			if r["op"] == op {
				out = append(out, r)
			}
		}
		return out
	}
	return byOp, &Deps{Engine: eng}
}

func imageData(v any) []string {
	images, _ := v.([]any)
	var out []string
	for _, image := range images {
		out = append(out, image.(map[string]any)["data"].(string))
	}
	return out
}

// /handoff, /btw and /prompt_builder take photos like a regular message,
// through the whole gateway (BotComponents) against a fake engine service
// and Bot API: the helper gets the caption, the saved path, and the image
// inline (generate, btw_seed); the new topic's first turn and the accepted
// prompt get the images inline (submit) with their saved paths in the text.
// The photos are never deleted.
func TestStagedCommandsCarryImages(t *testing.T) {
	ctx := t.Context()
	tg := newFlowTelegram(t)
	requests, d := stagedImagesService(t)
	d.Telegram = telegram.NewClient(token, telegram.Options{BaseURL: tg.srv.URL, Logger: quiet, Clock: &skipClock{}})
	d.Queues, d.Home, d.Log = bot.NewTopicQueues(ctx), t.TempDir(), quiet
	settings := Settings{Root: "/r"}
	c := BotComponents(ctx, *d, settings, ServiceParts(*d, settings))
	h := c.Messages.(*bot.Handler)
	hook := h.Commands.(*commands.Hook)
	hook.Statuses = nil
	settle := func() {
		for range 4 {
			c.Wait()
			d.Queues.Wait()
		}
	}

	forum, topic := true, int64(5)
	chat := telegram.Chat{ID: -100, Type: "supergroup", IsForum: &forum}
	from := &telegram.User{ID: 7}
	say := func(id int64, text string) {
		c.Messages.Dispatch(ctx, bot.Incoming{Message: &telegram.Message{ID: id, Chat: chat, ThreadID: &topic, From: from, Text: &text}})
		settle()
	}
	photo := func(id int64, caption, group string) *telegram.Message {
		m := &telegram.Message{ID: id, Chat: chat, ThreadID: &topic, From: from, Photo: []telegram.PhotoSize{{FileID: fmt.Sprintf("p%d", id), Width: 1, Height: 1}}}
		if caption != "" {
			m.Caption = &caption
		}
		if group != "" {
			m.MediaGroupID = &group
		}
		return m
	}
	saved := func(id int64) string {
		return filepath.Join(d.Home, "telegram", "-100", fmt.Sprintf("%d_voice.oga", id))
	}
	newTopicSubmit := func(n int) map[string]any {
		t.Helper()
		subs := requests("submit")
		if len(subs) != n {
			t.Fatalf("want %d submits, got %v", n, subs)
		}
		return subs[n-1]
	}

	t.Run("handoff with a captioned photo", func(t *testing.T) {
		say(10, "/handoff")
		c.Messages.Dispatch(ctx, bot.Incoming{Message: photo(11, "is correct to say that?", "")})
		settle()
		gen := requests("generate")
		if len(gen) != 1 || gen[0]["kind"] != "handoff" || gen[0]["goal"] != "is correct to say that?\n\nImage attachment saved at "+saved(11)+"." {
			t.Fatalf("the helper's goal: %v", gen)
		}
		if got := imageData(gen[0]["images"]); len(got) != 1 || got[0] != "IMG:11_voice.oga" {
			t.Fatalf("the helper's images: %v", gen[0]["images"])
		}
		sub := newTopicSubmit(1)
		if sub["thread_id"] != "telegram--100-topic-101" || sub["text"] != "GENERATED-handoff" || sub["delivery"] != "queue" {
			t.Fatalf("the new topic's first turn: %v", sub)
		}
		if got := imageData(sub["images"]); len(got) != 1 || got[0] != "IMG:11_voice.oga" {
			t.Fatalf("the new topic's images: %v", sub["images"])
		}
	})

	t.Run("btw with an album and no caption", func(t *testing.T) {
		say(20, "/btw")
		c.Messages.Dispatch(ctx, bot.Incoming{Message: photo(21, "", "g"), Grouped: []*telegram.Message{photo(22, "", "g")}})
		settle()
		seeds := requests("btw_seed")
		question := "Image attachment saved at " + saved(21) + ".\n\nImage attachment saved at " + saved(22) + "."
		if len(seeds) != 1 || seeds[0]["thread_id"] != "source" || seeds[0]["question"] != question {
			t.Fatalf("the side question: %v", seeds)
		}
		sub := newTopicSubmit(2)
		if sub["thread_id"] != "telegram--100-topic-102" || sub["text"] != "BTW-SEED\n\n"+question {
			t.Fatalf("the side topic's first turn: %v", sub)
		}
		if got := imageData(sub["images"]); len(got) != 2 || got[0] != "IMG:21_voice.oga" || got[1] != "IMG:22_voice.oga" {
			t.Fatalf("the side topic's images: %v", sub["images"])
		}
	})

	t.Run("prompt builder in a photo caption, then Accept", func(t *testing.T) {
		c.Messages.Dispatch(ctx, bot.Incoming{Message: photo(30, "/prompt_builder", "")})
		settle()
		gen := requests("generate")
		if len(gen) != 2 || gen[1]["kind"] != "prompt_builder" || gen[1]["text"] != "Image attachment saved at "+saved(30)+"." {
			t.Fatalf("the drafted intent: %v", gen)
		}
		if got := imageData(gen[1]["images"]); len(got) != 1 || got[0] != "IMG:30_voice.oga" {
			t.Fatalf("the prompt builder's images: %v", gen[1]["images"])
		}
		pending, ok := tg.find(0, func(f flowCall) bool { return f.Method == "sendMessage" && flowText(f) == "⏳ Building prompt…" })
		if !ok {
			t.Fatal("no draft")
		}
		data := "stg:a"
		h.HandleCallback(ctx, &telegram.CallbackQuery{ID: "q", From: *from, Data: &data,
			Message: &telegram.Message{ID: pending.ID, Chat: chat, ThreadID: &topic}})
		settle()
		sub := newTopicSubmit(3)
		if sub["thread_id"] != "source" || sub["text"] != "GENERATED-prompt_builder\n\nImage attachment saved at "+saved(30)+"." {
			t.Fatalf("the accepted turn: %v", sub)
		}
		if got := imageData(sub["images"]); len(got) != 1 || got[0] != "IMG:30_voice.oga" {
			t.Fatalf("the accepted turn's images: %v", sub["images"])
		}
	})

	for _, call := range tg.snapshot() {
		if call.Method != "deleteMessage" {
			continue
		}
		switch id, _ := call.Body["message_id"].(float64); int64(id) {
		case 11, 21, 22, 30:
			t.Fatalf("photo %v was deleted", id)
		}
	}
	if _, ok := tg.find(0, func(f flowCall) bool { return f.Method == "deleteMessage" && f.Body["message_id"] == float64(10) }); !ok {
		t.Fatal("the typed /handoff is cleaned up as before")
	}
}
