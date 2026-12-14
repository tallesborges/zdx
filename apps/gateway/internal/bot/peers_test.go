package bot

import (
	"context"
	"strings"
	"testing"

	"github.com/tallesborges/zdx/apps/gateway/internal/engine"
	"github.com/tallesborges/zdx/apps/gateway/internal/intake"
	"github.com/tallesborges/zdx/apps/gateway/internal/render"
	"github.com/tallesborges/zdx/apps/shared/telegram"
)

// Another orchestrator's message shows in the receiving topic as an
// attributed, escaped quote linked to the sender's topic, before the turn
// that answers it (the bridge waits on Before for that thread).
func TestPeerMessageNoticePostsInTheReceivingTopicFirst(t *testing.T) {
	t.Parallel()
	tg := newFakeTG(t)
	w := &WorkerNotices{Telegram: tg.client(), Log: quiet}
	title, url := "Implement <api>", "https://t.me/c/1234567890/10"
	ev := engine.Event{Type: engine.EventPeerMessage, ThreadID: "telegram--1001234567890-topic-20",
		Route: &engine.Route{Chat: -1001234567890, Topic: ptr(int64(20))},
		Peer:  &engine.PeerMessage{SourceThreadID: "telegram--1001234567890-topic-10", SourceTitle: &title, SourceURL: &url, Message: "the API & tests landed"}}
	w.Dispatch(context.Background(), ev)
	w.Before(context.Background(), ev.ThreadID)
	sends := tg.of("sendMessage")
	want := "📨 From 🎛 <a href=\"https://t.me/c/1234567890/10\">Implement &lt;api&gt;</a>\n<blockquote expandable>the API &amp; tests landed</blockquote>"
	if len(sends) != 1 || sends[0].body["text"] != want || sends[0].body["message_thread_id"] != float64(20) || sends[0].body["chat_id"] != float64(-1001234567890) {
		t.Fatalf("one notice in the receiving topic: %+v", sends)
	}

	// Without a title or link: the id's first characters, no anchor; a long
	// text is cut.
	long := strings.Repeat("x", PeerMessageMaxChars+10)
	got := PeerMessageNotice(engine.PeerMessage{SourceThreadID: "orchestrator-1", Message: long})
	if !strings.HasPrefix(got, "📨 From 🎛 orchestr\n") || !strings.Contains(got, strings.Repeat("x", PeerMessageMaxChars)+"…</blockquote>") || strings.Contains(got, "<a ") {
		t.Fatalf("fallback notice: %q", got)
	}
	// An event without a route posts nothing.
	w.Observe(context.Background(), engine.Event{Type: engine.EventPeerMessage, ThreadID: "x", Peer: ev.Peer})
	if len(tg.of("sendMessage")) != 1 {
		t.Fatal("an unrouted message posts no notice")
	}
}

// The sender's reply says the message is queued (not delivered), linking
// the receiving topic, after any worker links and before Open thread.
func TestReplyLinksAMessageQueuedForAnotherOrchestrator(t *testing.T) {
	t.Parallel()
	title, url := "Next <steps>", "https://t.me/c/1234567890/20"
	plan, err := TextPlanner{MiniAppBase: "https://t.me/x/app"}.PlanReply(context.Background(), "Done.", ReplyTarget{Chat: -1001234567890, Topic: ptr(int64(10))}, "orc-1",
		TurnLinks{Peers: []engine.PeerSend{{ThreadID: "orc-2", Title: &title, URL: &url}, {ThreadID: "orchestrator-3"}}})
	if err != nil {
		t.Fatal(err)
	}
	text := plan.Steps[0].Text
	want := "Done.\n\n📨 Queued for 🎛 <a href=\"https://t.me/c/1234567890/20\">Next &lt;steps&gt;</a>\n📨 Queued for 🎛 orchestr\n\n<a href=\"https://t.me/x/app?startapp=orc-1\">↗ Open thread</a>"
	if text != want {
		t.Fatalf("reply text:\n%q\nwant\n%q", text, want)
	}
	if render.AppendPeerLinks(nil, "x") != "x" {
		t.Fatal("no peers, no change")
	}
}

// Only what the user wrote or said can name an orchestrator: replied-to
// text, bot-made and tapped-suggestion messages, forwarded messages, and
// labelled (generated) clips give no authored text.
func TestAuthoredTextIsOnlyTheUsersOwnWords(t *testing.T) {
	t.Parallel()
	str := func(s string) *string { return &s }
	plain := userMessage(t, 1, "x")
	forwarded := Incoming{Message: msg(t, `{"message_id":2,"chat":{"id":-100,"type":"supergroup"},"text":"x","forward_origin":{"type":"user","date":1}}`)}
	album := Incoming{Message: plain.Message, Grouped: []*telegram.Message{forwarded.Message}}
	compose := engine.ComposeUserText{
		Text:    str("send to https://t.me/c/1/9"),
		ReplyTo: &engine.ReplyTo{Text: "see https://t.me/c/1/7", FromBot: true},
		Audios: []engine.ComposeAudio{
			{Path: "/a.oga", Transcript: str("and the other topic")},
			{Path: "/b.oga", Transcript: str("t.me/c/1/8"), Label: str("Note 1")},
		},
		Documents: []engine.ComposeDocument{{FileName: "t.me-c-1-6.txt"}},
	}
	// Only the voice note's transcript is the user's; the unlabelled
	// uploaded-audio transcript in Compose.Audios is not.
	res := intake.Result{Compose: compose, VoiceTranscripts: []string{"and the other topic"}}
	if got := authoredText(plain, res); got == nil || *got != "send to https://t.me/c/1/9\nand the other topic" {
		t.Fatalf("authored: %v", got)
	}
	for name, in := range map[string]Incoming{
		"synthetic": {Message: plain.Message, Synthetic: true},
		"suggested": {Message: plain.Message, Suggested: true},
		"forwarded": forwarded,
		"album":     album,
	} {
		if got := authoredText(in, res); got != nil {
			t.Errorf("%s: %q", name, *got)
		}
	}
	if got := authoredText(plain, intake.Result{Compose: engine.ComposeUserText{ReplyTo: compose.ReplyTo}}); got != nil {
		t.Fatalf("a reply quote alone is not authored: %q", *got)
	}
	uploaded := intake.Result{Compose: engine.ComposeUserText{Audios: []engine.ComposeAudio{{Path: "/rec.mp3", Transcript: str("send to orc-2")}}}}
	if got := authoredText(plain, uploaded); got != nil {
		t.Fatalf("an uploaded recording's transcript is not authored: %q", *got)
	}
}

// A routed message's submit carries its own words apart from the composed
// text: the replied-to bot message (with another topic's link) stays out.
func TestSubmitSendsTheAuthoredTextApart(t *testing.T) {
	t.Parallel()
	tg := newFakeTG(t)
	svc := newFakeSvc(t, []string{engine.CapOrdinarySubmit, engine.CapComposeUserText, engine.CapRecordDelivery})
	svc.submit = func(sc svcConn) {
		c := sc.conn
		write(c, map[string]any{"reply": "submitted", "thread_id": thread, "input_id": 1, "queued_ahead": 0, "in_turn": false})
		write(c, event(map[string]any{"type": "inputs_dropped", "thread_id": thread, "input_ids": []any{1}}))
		c.Close()
	}
	h, _ := newHandler(tg, svc, TopicInfo{ThreadID: thread, Kind: TopicProfile})
	in := Incoming{Message: msg(t, `{"message_id":42,"chat":{"id":-100,"type":"supergroup","is_forum":true},"message_thread_id":5,"from":{"id":7,"is_bot":false},"text":"please tell it","reply_to_message":{"message_id":40,"chat":{"id":-100,"type":"supergroup"},"from":{"id":1,"is_bot":true},"text":"📨 From 🎛 other https://t.me/c/1/9"}}`)}
	h.Dispatch(context.Background(), in)
	tg.waitFor(t, "the submit", func() bool { return len(svc.requests("submit")) == 1 })
	sub := svc.requests("submit")[0]
	if sub["authored_text"] != "please tell it" {
		t.Fatalf("authored text: %v", sub)
	}
	if compose := svc.requests("compose_user_text"); len(compose) != 1 || compose[0]["reply_to"] == nil {
		t.Fatalf("the reply still reaches the composed text: %v", compose)
	}
	h.Wait()
}
