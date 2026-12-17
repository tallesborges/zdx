package commands

import (
	"context"
	"errors"
	"fmt"
	"reflect"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/tallesborges/zdx/apps/gateway/internal/engine"
)

type stagingRig struct {
	tg      *fakeTG
	d       *fakeDispatch
	topics  *fakeTopics
	seeds   *fakeSeeds
	threads *fakeThreads
	gen     *fakeGen
	comp    *fakeComposer
	h       *Handler
	advance func(time.Duration)
}

func newStaging(thread Thread) *stagingRig {
	now, advance := fixed(time.Date(2026, 11, 13, 9, 30, 0, 0, time.UTC))
	r := &stagingRig{tg: newTG(), d: &fakeDispatch{}, topics: &fakeTopics{next: 500}, seeds: &fakeSeeds{}, threads: &fakeThreads{}, gen: &fakeGen{}, comp: &fakeComposer{}, advance: advance}
	r.h = &Handler{
		Telegram: r.tg, Dispatch: r.d, Topics: r.topics, Threads: r.threads, Seeds: r.seeds, Generator: r.gen, Composer: r.comp,
		Resolver: fakeResolver{thread: thread}, Now: now,
	}
	return r
}

// fakeComposer composes like Rust's compose_user_text for text and saved
// images: the text, then one line per image.
type fakeComposer struct {
	mu   sync.Mutex
	reqs []engine.ComposeUserText
	err  error
}

func (c *fakeComposer) ComposeUserText(_ context.Context, req engine.ComposeUserText) (string, error) {
	c.mu.Lock()
	defer c.mu.Unlock()
	c.reqs = append(c.reqs, req)
	if c.err != nil {
		return "", c.err
	}
	var parts []string
	if req.Text != nil {
		parts = append(parts, *req.Text)
	}
	for _, image := range req.Images {
		parts = append(parts, "Image attachment saved at "+image.Path+".")
	}
	return strings.Join(parts, "\n\n"), nil
}

// photoMsg is a topic message with a caption and one loaded image per path.
func photoMsg(id int64, caption string, paths ...string) Message {
	m := topicMsg(id, caption)
	m.HasMedia = true
	m.Media = &Media{}
	for i, path := range paths {
		m.Media.Compose.Images = append(m.Media.Compose.Images, engine.ComposeImage{Path: path, Delivery: engine.ImageDelivery{Type: "inline"}})
		m.Media.Images = append(m.Media.Images, engine.InputImage{MimeType: "image/jpeg", Data: fmt.Sprintf("IMG-%d-%d", id, i)})
	}
	return m
}

func deletedAny(r *stagingRig, ids ...int64) bool {
	for _, d := range r.tg.deleted() {
		for _, id := range ids {
			if d == id {
				return true
			}
		}
	}
	return false
}

func (r *stagingRig) msg(t *testing.T, id int64, text string, thread Thread) bool {
	t.Helper()
	return r.h.HandleMessage(context.Background(), topicMsg(id, text), thread)
}

func TestBtwOpensTheSideTopicWithoutAccept(t *testing.T) {
	th := ordinary()
	r := newStaging(th)
	if !r.msg(t, 10, "/btw", th) {
		t.Fatal("/btw not handled")
	}
	ask := r.tg.lastSend(t)
	if !strings.HasPrefix(ask.text, "💬 <b>Side question</b>\nSend your question") || buttons(ask.markup) != "🎛 Model=stg:m,🗑 Discard=stg:d" {
		t.Fatalf("ask card %q %s", ask.text, buttons(ask.markup))
	}
	if r.h.BtwCommandID(threadOf7, false) != 10 || r.h.BtwCommandID(threadOf7, true) != 0 || !r.h.HasLiveSession(threadOf7) {
		t.Fatal("a live /btw session waits for its question")
	}

	// A message already in flight when the command came is not its input.
	if r.msg(t, 9, "older", th) {
		t.Fatal("an older message is not staged input")
	}
	synthetic := topicMsg(11, "feedback")
	synthetic.Synthetic = true
	if r.h.HandleMessage(context.Background(), synthetic, th) {
		t.Fatal("a synthetic prompt is never staged input")
	}

	if !r.msg(t, 12, "why <T>?", th) {
		t.Fatal("the question is consumed")
	}
	if len(r.topics.names) != 1 || r.topics.names[0] != "Btw 2026-11-13 09:30" {
		t.Fatalf("topics %v", r.topics.names)
	}
	newThread := "telegram--1001234567890-topic-501"
	if len(r.threads.setups) != 1 || r.threads.setups[0] != (ThreadSetup{ThreadID: newThread, HandoffFrom: threadOf7, PendingTitle: true}) {
		t.Fatalf("recorded %+v", r.threads.setups)
	}
	sends := r.tg.of("send")
	record := sends[len(sends)-2]
	if *record.topic != 501 || record.text != "💬 <b>Side question</b>\n<blockquote>why &lt;T&gt;?</blockquote>\n↩ <a href=\"https://t.me/c/1234567890/7\">Back to the source topic</a>" {
		t.Fatalf("record %+v", record)
	}
	link := sends[len(sends)-1]
	if *link.topic != topicID || link.reply != nil || link.text != "💬 <b>Side question created</b> → <a href=\"https://t.me/c/1234567890/501\">Btw 2026-11-13 09:30</a>" {
		t.Fatalf("link %+v", link)
	}
	if len(r.d.sent) != 1 || r.d.sent[0].Text != "[side question from thread "+threadOf7+"]\n\nwhy <T>?" || r.d.sent[0].MessageID != 501 || *r.d.sent[0].Topic != 501 {
		t.Fatalf("seed %+v", r.d.sent)
	}
	if got := r.tg.deleted(); len(got) != 3 || got[0] != ask.id || got[1] != 10 || got[2] != 12 {
		t.Fatalf("cleanup deleted %v", got)
	}
	if r.h.HasLiveSession(threadOf7) {
		t.Fatal("the session is done")
	}
}

func TestBtwFailureKeepsTheSession(t *testing.T) {
	th := ordinary()
	r := newStaging(th)
	r.msg(t, 10, "/btw", th)
	r.topics.err = errors.New("not enough rights")
	r.msg(t, 11, "q", th)
	if got := r.tg.lastSend(t); !strings.Contains(got.text, "Couldn't open the side topic:\n<pre>create forum topic: not enough rights</pre>") || *got.reply != 11 {
		t.Fatalf("failure %+v", got)
	}
	if !r.h.HasLiveSession(threadOf7) || len(r.d.sent) != 0 {
		t.Fatal("the next message retries")
	}
	r.topics.err = nil
	r.msg(t, 12, "q again", th)
	if len(r.d.sent) != 1 {
		t.Fatal("retry opened the topic")
	}
}

func TestStagingNeedsAForumTopicAndExpires(t *testing.T) {
	th := Thread{ID: "telegram-42", Kind: KindOrdinary}
	r := newStaging(th)
	r.h.HandleMessage(context.Background(), Message{Chat: privateID, ChatType: "private", ID: 3, UserID: privateID, Text: "/handoff"}, th)
	if got := r.tg.lastSend(t).text; got != "/handoff needs a forum topic (a group with topics enabled)." {
		t.Fatalf("private /handoff %q", got)
	}

	ot := ordinary()
	r.msg(t, 10, "/prompt_builder", ot)
	r.advance(StagingTTL + time.Second)
	if r.msg(t, 11, "late", ot) {
		t.Fatal("an expired session lets the message run as a turn")
	}
	if got := r.tg.deleted(); len(got) != 2 {
		t.Fatalf("expired cleanup %v", got)
	}

	r.msg(t, 20, "/prompt_builder", ot)
	if !r.msg(t, 21, " /cancel ", ot) {
		t.Fatal("/cancel is consumed")
	}
	if r.h.HasLiveSession(threadOf7) || len(r.tg.deleted()) != 5 {
		t.Fatalf("cancel deleted %v", r.tg.deleted())
	}
	if r.msg(t, 22, "/cancel", ot) {
		t.Fatal("/cancel without a session is a normal message")
	}
}

func TestHandoffRoleModelAndFailClosed(t *testing.T) {
	th := Thread{ID: threadOf7, Kind: KindProfile, Profile: OrchestratorProfile}
	r := newStaging(th)
	r.msg(t, 10, "/handoff", th)
	card := r.tg.lastSend(t)
	if buttons(card.markup) != "🎛 Model=stg:m,Continue as: Orchestrator=stg:r | 🗑 Discard=stg:d" {
		t.Fatalf("handoff card %s", buttons(card.markup))
	}
	if c, ok := r.h.Card(threadOf7); !ok || c.Profile != OrchestratorProfile || c.Model != nil {
		t.Fatalf("card %+v", c)
	}

	// The role toggles in place; the text stays.
	r.h.HandleCallback(context.Background(), callback(forumChat, ptr(topicID), card.id, "stg:r"))
	if m := r.tg.of("markup"); len(m) != 1 || !strings.Contains(buttons(m[0].markup), "Continue as: Agent=stg:r") {
		t.Fatalf("role edit %+v", m)
	}
	r.h.HandleCallback(context.Background(), callback(forumChat, ptr(topicID), card.id, "stg:r"))
	if a := r.tg.answers(); a[0] != "The new topic continues as Agent" || a[1] != "The new topic continues as Orchestrator" {
		t.Fatalf("answers %v", a)
	}

	// The model picker is not built: the button says so.
	r.h.HandleCallback(context.Background(), callback(forumChat, ptr(topicID), card.id, "stg:m"))
	if a := r.tg.answers(); a[2] != "Not available in this gateway build yet" {
		t.Fatalf("picker answer %v", a)
	}
	pick := "openai:gpt-6@high"
	if !r.h.FinishModelPick(context.Background(), threadOf7, forumChat, card.id, &pick) {
		t.Fatal("the session is live")
	}
	if e := r.tg.of("edit"); !strings.HasSuffix(e[0].text, "\n\nNew topic model: <code>openai:gpt-6@high</code>") {
		t.Fatalf("card after pick %q", e[0].text)
	}

	// Generation fails: the session stays, the card offers the role again.
	r.gen.err = errors.New("generate unsupported")
	r.msg(t, 11, "continue the release", th)
	e := r.tg.of("edit")
	if last := e[len(e)-1]; last.text != "⚠️ Handoff failed:\n<pre>generate unsupported</pre>\nSend another message to retry, or /cancel." || !strings.Contains(buttons(last.markup), "Continue as: Orchestrator") {
		t.Fatalf("failure edit %+v", last)
	}

	// An orchestrator handoff whose profile cannot be recorded fails closed.
	r.gen.err = nil
	r.gen.text = "Goal: ship\n\n- step"
	r.threads.err = errors.New("profile does not load")
	r.msg(t, 12, "again", th)
	e = r.tg.of("edit")
	if last := e[len(e)-1]; !strings.Contains(last.text, "record the profile on the handoff thread: profile does not load") {
		t.Fatalf("fail-closed edit %q", last.text)
	}
	if len(r.d.sent) != 0 {
		t.Fatal("no seed runs where an orchestrator was asked for")
	}

	r.threads.err = nil
	r.msg(t, 13, "third", th)
	if r.topics.names[len(r.topics.names)-1] != "🎛️ Handoff 2026-11-13 09:30" {
		t.Fatalf("orchestrator topic name %v", r.topics.names)
	}
	last := r.threads.setups[len(r.threads.setups)-1]
	if last.Profile != OrchestratorProfile || last.Model == nil || *last.Model != pick {
		t.Fatalf("recorded %+v", last)
	}
	if got := r.d.sent[0].Text; got != r.gen.text {
		t.Fatalf("seed %q", got)
	}
	sends := r.tg.of("send")
	if rec := sends[len(sends)-2].text; !strings.HasPrefix(rec, "🔀 <b>Handoff context</b>\n<blockquote>") || !strings.HasSuffix(rec, "Back to the source topic</a>") {
		t.Fatalf("record %q", rec)
	}
	if !strings.HasPrefix(sends[len(sends)-1].text, "🔀 <b>Handoff created</b> → ") {
		t.Fatalf("link %q", sends[len(sends)-1].text)
	}
	if r.h.HasLiveSession(threadOf7) {
		t.Fatal("done")
	}
	if strings.Join(r.gen.got, "|") != "handoff:"+threadOf7+":continue the release|handoff:"+threadOf7+":again|handoff:"+threadOf7+":third" {
		t.Fatalf("generations %v", r.gen.got)
	}
}

func TestHandoffPinsTheStartModelWithoutAPick(t *testing.T) {
	th := ordinary()
	r := newStaging(th)
	r.seeds.start = StartModel{Pin: ptr("anthropic:big@low")}
	r.gen.text = "ctx"
	r.msg(t, 10, "/handoff", th)
	r.msg(t, 11, "go", th)
	got := r.threads.setups[0]
	if got.Profile != "" || got.Model == nil || *got.Model != "anthropic:big@low" || r.topics.names[0] != "Handoff 2026-11-13 09:30" {
		t.Fatalf("recorded %+v %v", got, r.topics.names)
	}

	r.seeds.startErr = errors.New("this chat's workspace config does not load")
	r.msg(t, 20, "/handoff", th)
	r.msg(t, 21, "go", th)
	if len(r.topics.names) != 1 {
		t.Fatal("nothing is created when the start model does not resolve")
	}
}

func TestPromptBuilderAcceptRunsHere(t *testing.T) {
	th := ordinary()
	r := newStaging(th)
	r.gen.text = "**Fix** the build"
	r.msg(t, 10, "/prompt-builder", th)
	if got := buttons(r.tg.lastSend(t).markup); got != "🗑 Discard=stg:d" {
		t.Fatalf("prompt builder card %s", got)
	}
	empty := topicMsg(11, "")
	r.h.HandleMessage(context.Background(), empty, th)
	if got := r.tg.lastSend(t).text; got != "Send text, a voice note, or images describing the prompt you want, or /cancel to abort." {
		t.Fatalf("hint %q", got)
	}
	voice := topicMsg(12, "")
	voice.Transcript = "fix the build"
	r.h.HandleMessage(context.Background(), voice, th)
	pending := r.tg.lastSend(t)
	if pending.text != "⏳ Building prompt…" {
		t.Fatalf("pending %q", pending.text)
	}
	e := r.tg.of("edit")
	if e[0].id != pending.id || !strings.Contains(e[0].text, "🛠 <b>Prompt preview</b>\n\n<b>Fix</b> the build") || buttons(e[0].markup) != "✅ Accept=stg:a,🗑 Discard=stg:d" {
		t.Fatalf("preview %+v", e[0])
	}
	if r.gen.got[0] != "prompt:"+threadOf7+":fix the build" {
		t.Fatalf("generated %v", r.gen.got)
	}

	r.h.HandleCallback(context.Background(), callback(forumChat, ptr(topicID), pending.id, "stg:a"))
	e = r.tg.of("edit")
	if e[len(e)-1].text != "▶️ Prompt accepted — running…" {
		t.Fatalf("accept edit %q", e[len(e)-1].text)
	}
	for _, id := range r.tg.deleted() {
		if id == pending.id {
			t.Fatal("the preview stays as the reply anchor")
		}
	}
	if len(r.d.sent) != 1 || r.d.sent[0].Text != r.gen.text || r.d.sent[0].MessageID != pending.id || *r.d.sent[0].Topic != topicID {
		t.Fatalf("dispatched %+v", r.d.sent)
	}

	// A card from before a restart clears itself.
	r.h.HandleCallback(context.Background(), callback(forumChat, ptr(topicID), pending.id, "stg:a"))
	r.h.HandleCallback(context.Background(), callback(forumChat, ptr(topicID), 77, "stg:d"))
	a := r.tg.answers()
	if a[len(a)-2] != "Session expired after restart — re-run the command" || a[len(a)-1] != "Discarded ✓" {
		t.Fatalf("stale answers %v", a)
	}
	if d := r.tg.deleted(); d[len(d)-1] != 77 {
		t.Fatalf("stale discard deleted %v", d)
	}
}

func TestStagedCommandsNeedTheirDependencies(t *testing.T) {
	th := ordinary()
	r := newStaging(th)
	r.h.Generator = nil
	for _, text := range []string{"/handoff", "/prompt_builder"} {
		if r.msg(t, 10, text, th) {
			t.Errorf("%s needs generate", text)
		}
	}
	if !r.msg(t, 11, "/btw", th) {
		t.Fatal("/btw makes no generation")
	}
	r.h.Topics = nil
	if r.msg(t, 12, "/btw", th) {
		t.Fatal("/btw needs topic creation")
	}
}

// The reported case: /handoff, then a photo with a caption. The helper
// gets the caption and the saved path (as a regular turn reads the photo)
// with the image inline, and so does the new topic's first turn. The photo
// stays in the chat; the rest of the staging messages go.
func TestHandoffTakesThePhotoWithItsCaption(t *testing.T) {
	ctx := context.Background()
	th := ordinary()
	r := newStaging(th)
	r.gen.text = "[Handoff from thread x]\n\nUser message:\nis correct to say that?"
	r.msg(t, 10, "/handoff", th)
	photo := photoMsg(11, "is correct to say that?", "/saved/-100/11_photo.jpg")
	if !r.h.HandleMessage(ctx, photo, th) {
		t.Fatal("the photo is the handoff input")
	}
	goal := "is correct to say that?\n\nImage attachment saved at /saved/-100/11_photo.jpg."
	if len(r.gen.got) != 1 || r.gen.got[0] != "handoff:"+threadOf7+":"+goal {
		t.Fatalf("the helper's goal %v", r.gen.got)
	}
	if !reflect.DeepEqual(r.gen.images[0], photo.Media.Images) {
		t.Fatalf("the helper's images %+v", r.gen.images)
	}
	if c := r.comp.reqs[0]; c.Text == nil || *c.Text != "is correct to say that?" || c.ReplyTo != nil || !reflect.DeepEqual(c.Images, photo.Media.Compose.Images) {
		t.Fatalf("composed from %+v", c)
	}
	if len(r.d.sent) != 1 || r.d.sent[0].Text != r.gen.text || !reflect.DeepEqual(r.d.sent[0].Images, photo.Media.Images) || len(r.d.sent[0].Attachments.Images) != 0 {
		t.Fatalf("the seed turn %+v", r.d.sent)
	}
	if !deletedAny(r, 10) || deletedAny(r, 11) {
		t.Fatalf("cleanup deleted %v: the command goes, the photo stays", r.tg.deleted())
	}

	// Without a caption the photo alone is the input.
	r.msg(t, 20, "/handoff", th)
	if !r.h.HandleMessage(ctx, photoMsg(21, "", "/saved/-100/21_photo.jpg"), th) {
		t.Fatal("a photo without a caption is the handoff input")
	}
	if got := r.gen.got[1]; got != "handoff:"+threadOf7+":Image attachment saved at /saved/-100/21_photo.jpg." {
		t.Fatalf("goal without a caption %q", got)
	}
	if c := r.comp.reqs[1]; c.Text != nil {
		t.Fatalf("no caption, no text: %+v", c)
	}
	if len(r.d.sent) != 2 || len(r.d.sent[1].Images) != 1 {
		t.Fatalf("the second seed %+v", r.d.sent)
	}
}

// An album answers /btw with every image: the side topic's first turn
// can see them all.
func TestBtwTakesAnAlbum(t *testing.T) {
	th := ordinary()
	r := newStaging(th)
	r.msg(t, 10, "/btw", th)
	album := photoMsg(11, "", "/saved/a.jpg", "/saved/b.jpg")
	if !r.h.HandleMessage(context.Background(), album, th) {
		t.Fatal("the album is the question")
	}
	question := "Image attachment saved at /saved/a.jpg.\n\nImage attachment saved at /saved/b.jpg."
	if len(r.d.sent) != 1 || r.d.sent[0].Text != "[side question from thread "+threadOf7+"]\n\n"+question {
		t.Fatalf("the seed %+v", r.d.sent)
	}
	if !reflect.DeepEqual(r.d.sent[0].Images, album.Media.Images) || len(r.d.sent[0].Images) != 2 {
		t.Fatalf("the side topic's images %+v", r.d.sent[0].Images)
	}
	sends := r.tg.of("send")
	if record := sends[len(sends)-2].text; !strings.Contains(record, "/saved/a.jpg") || !strings.Contains(record, "/saved/b.jpg") {
		t.Fatalf("the record %q", record)
	}
	if deletedAny(r, 11) || r.h.HasLiveSession(threadOf7) {
		t.Fatal("the album stays and the session is done")
	}
}

// Accept runs the drafted prompt with the images it was drafted from: inline,
// and their saved files for compose_user_text. A newer text-only draft runs
// without them.
func TestPromptBuilderAcceptRunsWithTheImages(t *testing.T) {
	ctx := context.Background()
	th := ordinary()
	r := newStaging(th)
	r.gen.text = "Describe the screen in detail."
	r.msg(t, 10, "/prompt_builder", th)
	photo := photoMsg(11, "a prompt for this screen", "/saved/screen.png")
	r.h.HandleMessage(ctx, photo, th)
	if r.gen.got[0] != "prompt:"+threadOf7+":a prompt for this screen\n\nImage attachment saved at /saved/screen.png." || !reflect.DeepEqual(r.gen.images[0], photo.Media.Images) {
		t.Fatalf("the helper got %v %+v", r.gen.got, r.gen.images)
	}
	preview := r.tg.lastSend(t)
	r.h.HandleCallback(ctx, callback(forumChat, ptr(topicID), preview.id, "stg:a"))
	if len(r.d.sent) != 1 {
		t.Fatalf("accepted %+v", r.d.sent)
	}
	accepted := r.d.sent[0]
	if accepted.Text != r.gen.text || !reflect.DeepEqual(accepted.Images, photo.Media.Images) ||
		!reflect.DeepEqual(accepted.Attachments.Images, photo.Media.Compose.Images) || accepted.Attachments.Text != nil {
		t.Fatalf("the accepted turn %+v", accepted)
	}
	if deletedAny(r, 11) || !deletedAny(r, 10) {
		t.Fatalf("deleted %v", r.tg.deleted())
	}

	r.msg(t, 20, "/prompt_builder", th)
	r.h.HandleMessage(ctx, photoMsg(21, "first", "/saved/one.png"), th)
	r.msg(t, 22, "without the image", th)
	again := r.tg.lastSend(t)
	r.h.HandleCallback(ctx, callback(forumChat, ptr(topicID), again.id, "stg:a"))
	if last := r.d.sent[len(r.d.sent)-1]; len(last.Images) != 0 || len(last.Attachments.Images) != 0 {
		t.Fatalf("a text-only draft runs without images: %+v", last)
	}
	if len(r.gen.images[2]) != 0 {
		t.Fatalf("the text-only intent sends no images: %+v", r.gen.images)
	}
}

// A staged command in a photo's caption starts with the photo as its input;
// a voice note's caption stays no command.
func TestStagedCommandInAPhotoCaption(t *testing.T) {
	ctx := context.Background()
	th := ordinary()
	r := newStaging(th)
	r.gen.text = "generated"
	for i, cmd := range []string{"/btw", "/handoff", "/prompt_builder"} {
		id := int64(10 * (i + 1))
		photo := photoMsg(id, cmd, fmt.Sprintf("/saved/%d.jpg", id))
		if !r.h.HandleMessage(ctx, photo, th) {
			t.Fatalf("%s in a caption is handled", cmd)
		}
		if c := r.comp.reqs[len(r.comp.reqs)-1]; c.Text != nil || len(c.Images) != 1 {
			t.Fatalf("%s: the caption is the command, not input: %+v", cmd, c)
		}
		if deletedAny(r, id) {
			t.Fatalf("%s: the photo stays", cmd)
		}
	}
	if len(r.d.sent) != 2 || len(r.d.sent[0].Images) != 1 || len(r.d.sent[1].Images) != 1 {
		t.Fatalf("the btw and handoff topics run with the photo: %+v", r.d.sent)
	}
	if r.d.sent[0].Text != "[side question from thread "+threadOf7+"]\n\nImage attachment saved at /saved/10.jpg." {
		t.Fatalf("btw seed %q", r.d.sent[0].Text)
	}
	if got := strings.Join(r.gen.got, "|"); got != "handoff:"+threadOf7+":Image attachment saved at /saved/20.jpg.|prompt:"+threadOf7+":Image attachment saved at /saved/30.jpg." {
		t.Fatalf("generations %s", got)
	}
	if len(r.gen.images) != 2 || len(r.gen.images[0]) != 1 || len(r.gen.images[1]) != 1 {
		t.Fatalf("the helpers got the photos: %+v", r.gen.images)
	}
	if !r.h.HasLiveSession(threadOf7) {
		t.Fatal("the prompt builder waits for Accept")
	}

	voice := topicMsg(40, "/btw")
	voice.HasMedia = true
	r2 := newStaging(th)
	if r2.h.HandleMessage(ctx, voice, th) || r2.h.HasLiveSession(threadOf7) {
		t.Fatal("a voice note's caption is no command")
	}
}

// When the attachments cannot be read, the session stays and the user is
// told; nothing is generated.
func TestStagedImagesThatCannotBeReadKeepTheSession(t *testing.T) {
	th := ordinary()
	r := newStaging(th)
	r.comp.err = errors.New("compose_user_text unsupported")
	r.msg(t, 10, "/handoff", th)
	if !r.h.HandleMessage(context.Background(), photoMsg(11, "look", "/saved/x.jpg"), th) {
		t.Fatal("consumed")
	}
	if got := r.tg.lastSend(t); !strings.Contains(got.text, "Couldn't read the attachments") || *got.reply != 11 {
		t.Fatalf("notice %+v", got)
	}
	if len(r.gen.got) != 0 || !r.h.HasLiveSession(threadOf7) {
		t.Fatal("nothing generated; the next message retries")
	}
	r.comp.err = nil
	r.h.HandleMessage(context.Background(), photoMsg(12, "look", "/saved/x.jpg"), th)
	if len(r.d.sent) != 1 || len(r.d.sent[0].Images) != 1 {
		t.Fatalf("the retry hands off with the image: %+v", r.d.sent)
	}
}
