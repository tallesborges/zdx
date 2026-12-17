package gateway

import (
	"bytes"
	"context"
	"encoding/base64"
	"encoding/json"
	"fmt"
	"image"
	"image/color"
	"image/png"
	"strings"
	"testing"

	"github.com/tallesborges/zdx/apps/gateway/internal/engine"
	"github.com/tallesborges/zdx/apps/gateway/internal/sandbox"
)

// flowPNG is the image every fake photo download serves.
var flowPNG = func() []byte {
	img := image.NewRGBA(image.Rect(0, 0, 2, 2))
	img.Set(0, 0, color.RGBA{R: 200, A: 255})
	var b bytes.Buffer
	if err := png.Encode(&b, img); err != nil {
		panic(err)
	}
	return b.Bytes()
}()

// sayPhoto posts a photo (file id fileID) in topic of chat -100, with an
// optional caption and album id, and returns its id.
func (g *realGateway) sayPhoto(topic int64, caption, fileID, group string) int64 {
	g.update++
	g.msgID++
	extra := ""
	if caption != "" {
		quoted, _ := json.Marshal(caption)
		extra += `,"caption":` + string(quoted)
	}
	if group != "" {
		extra += fmt.Sprintf(`,"media_group_id":%q`, group)
	}
	g.tg.push(fmt.Sprintf(`{"update_id":%d,"message":{"message_id":%d,"message_thread_id":%d,"is_topic_message":true,"chat":{"id":-100,"type":"supergroup","is_forum":true},"from":{"id":7,"is_bot":false},"photo":[{"file_id":%q,"file_unique_id":"u-%s","width":2,"height":2,"file_size":%d}]%s}}`,
		g.update, g.msgID, topic, fileID, fileID, len(flowPNG), extra))
	return g.msgID
}

// imageRequest is a recorded model request whose user messages carry
// images: their text and the images' base64 data.
type imageRequest struct {
	text   string
	images []string
}

// imageRequests are the recorded model requests from index from on that
// carry images in a user message.
func (g *realGateway) imageRequests(from int) []imageRequest {
	g.mu.Lock()
	prompts := append([]string(nil), g.prompts[from:]...)
	g.mu.Unlock()
	var out []imageRequest
	for _, raw := range prompts {
		var body struct {
			Messages []struct {
				Role    string          `json:"role"`
				Content json.RawMessage `json:"content"`
			} `json:"messages"`
		}
		if json.Unmarshal([]byte(raw), &body) != nil {
			continue
		}
		var req imageRequest
		for _, m := range body.Messages {
			var blocks []struct {
				Type   string `json:"type"`
				Text   string `json:"text"`
				Source struct {
					Data string `json:"data"`
				} `json:"source"`
			}
			if m.Role != "user" || json.Unmarshal(m.Content, &blocks) != nil {
				continue
			}
			for _, b := range blocks {
				switch b.Type {
				case "text":
					req.text += b.Text + "\n"
				case "image":
					req.images = append(req.images, b.Source.Data)
				}
			}
		}
		if len(req.images) > 0 {
			out = append(out, req)
		}
	}
	return out
}

func (g *realGateway) promptCount() int {
	g.mu.Lock()
	defer g.mu.Unlock()
	return len(g.prompts)
}

// withText is the one image request whose user text holds marker.
func withText(t *testing.T, reqs []imageRequest, marker string) imageRequest {
	t.Helper()
	var found []imageRequest
	for _, r := range reqs {
		if strings.Contains(r.text, marker) {
			found = append(found, r)
		}
	}
	if len(found) != 1 {
		t.Fatalf("want one image request with %q, got %d of %d", marker, len(found), len(reqs))
	}
	return found[0]
}

// /handoff, /btw and /prompt_builder with photos through the whole gateway
// and the real engine service (Go coordinator, real zdx runner, its Go media
// helper), against the mock model: the photo reaches the handoff and prompt
// builder helpers' model requests inline, and the first turn of the new
// topic or the accepted prompt, each with the saved path in the text.
func TestRealGatewayStagedImages(t *testing.T) {
	cfg := fmt.Sprintf("model = %q\ntitle_model = %q\ntldr_model = %q\nhandoff_model = %q\nprompt_builder_model = %q\n"+
		"[telegram]\nbot_token = \"1:SYNTHETIC\"\nallowlist_user_ids = [7]\nallowlist_chat_ids = [-100, -200]\n",
		flowModel, flowModel, flowModel, flowModel, flowModel)
	g := startRealGateway(t, cfg, "ZDX_GO="+sandbox.ZdxGo(t))
	if err := g.eng.RequireAll(context.Background(), engine.CapGenerate, engine.CapGenerateImages, engine.CapPrepareImage); err != nil {
		sandbox.RustFeatureMissing(t, err.Error())
	}
	photo64 := base64.StdEncoding.EncodeToString(flowPNG)
	one := func(t *testing.T, r imageRequest, n int) {
		t.Helper()
		if len(r.images) != n {
			t.Fatalf("want %d images, got %d: %.300q", n, len(r.images), r.text)
		}
		for _, data := range r.images {
			if data != photo64 {
				t.Fatalf("the image is not the photo: %.40q", data)
			}
		}
		if !strings.Contains(r.text, "Image attachment saved at ") {
			t.Fatalf("no saved path: %.600q", r.text)
		}
	}
	created := func(from int) (float64, string) {
		c := g.wait("a new topic", from, func(c flowCall) bool { return c.Method == "createForumTopic" })
		topic := c.Body["topic"].(float64)
		return topic, fmt.Sprintf("telegram--100-topic-%d", int64(topic))
	}

	from := g.mark()
	g.say(0, "plan the synthetic trip")
	topic, thread := created(from)
	g.wait("the first answer", from, sendIn(topic, "MOCK-"))
	g.waitSettled(thread)
	var photos []int64

	t.Run("handoff with a captioned photo", func(t *testing.T) {
		from, prompts := g.mark(), g.promptCount()
		g.say(int64(topic), "/handoff")
		g.wait("the /handoff ask", from, sendIn(topic, "🔀 <b>Handoff</b>"))
		photos = append(photos, g.sayPhoto(int64(topic), "is correct to say that?", "img1", ""))
		hand, handThread := created(from)
		g.wait("the handoff answer", from, sendIn(hand, "MOCK-"))
		g.wait("the handoff notice", from, sendIn(topic, "🔀 <b>Handoff created</b>"))
		g.waitSettled(handThread)
		reqs := g.imageRequests(prompts)
		helper := withText(t, reqs, "You write background context")
		one(t, helper, 1)
		if !strings.Contains(helper.text, "is correct to say that?") {
			t.Fatalf("the helper lost the caption: %.600q", helper.text)
		}
		one(t, withText(t, reqs, "[Handoff from thread "+thread), 1)
	})

	t.Run("btw with an album", func(t *testing.T) {
		from, prompts := g.mark(), g.promptCount()
		g.say(int64(topic), "/btw")
		g.wait("the /btw ask", from, sendIn(topic, "💬 <b>Side question</b>"))
		photos = append(photos, g.sayPhoto(int64(topic), "", "img2", "album"), g.sayPhoto(int64(topic), "", "img3", "album"))
		side, sideThread := created(from)
		g.wait("the side answer", from, sendIn(side, "MOCK-"))
		g.waitSettled(sideThread)
		one(t, withText(t, g.imageRequests(prompts), "[Side question from thread "+thread), 2)
	})

	t.Run("prompt builder in a photo caption, then Accept", func(t *testing.T) {
		from, prompts := g.mark(), g.promptCount()
		photos = append(photos, g.sayPhoto(int64(topic), "/prompt_builder", "img4", ""))
		draft := g.wait("the draft", from, func(c flowCall) bool {
			id, _ := c.Body["message_id"].(float64)
			_, ok := g.tg.button(int64(id), "Accept")
			return c.Method == "editMessageText" && ok && strings.Contains(flowText(c), "MOCK-")
		})
		one(t, withText(t, g.imageRequests(prompts), "You are a prompt construction tool"), 1)
		accepted := g.promptCount()
		g.tap(int64(draft.Body["message_id"].(float64)), int64(topic), "Accept")
		g.wait("the accepted prompt's turn", from, func(c flowCall) bool {
			return c.Method == "sendMessage" && flowTopic(c) == topic && strings.HasPrefix(flowText(c), "MOCK-")
		})
		g.waitSettled(thread)
		reqs := g.imageRequests(accepted)
		if len(reqs) != 1 {
			t.Fatalf("want the accepted turn's one request with the image, got %d", len(reqs))
		}
		one(t, reqs[0], 1)
	})

	for _, c := range g.tg.snapshot() {
		id, _ := c.Body["message_id"].(float64)
		for _, p := range photos {
			if c.Method == "deleteMessage" && int64(id) == p {
				t.Fatalf("photo %d was deleted", p)
			}
		}
	}
}
