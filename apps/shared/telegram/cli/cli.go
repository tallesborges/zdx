// Package cli is `zdx-go telegram`, the outbound Telegram sender Rust runs
// for `zdx telegram post|send-message|send-document|create-topic` and the
// Telegram tool (crates/zdx-engine/src/telegram.rs is its one client). Rust
// resolves the bot token and records each delivered post in the destination
// thread; this command only talks to Telegram.
//
// `post` takes Markdown and renders it as the bot renders a chat reply
// (markup.ToTelegramHTMLStrict: raw HTML is escaped and shown as written),
// checks the rendered text, and sends it as HTML once. `send-message` sends
// its text raw with the requested parse mode.
//
// The token comes from $ZDX_TELEGRAM_BOT_TOKEN, never from arguments. One
// JSON request on stdin, one JSON reply on stdout, which always carries
// "protocol". "silent": true on a send sets Telegram's disable_notification
// (recipients get a notification without sound); create-topic refuses it,
// because createForumTopic has no such option. A send replies with its
// receipt (chat_id, message_thread_id, message_id, url); a failure replies
// {"protocol":2,"error":{"class":...,"message":...}}. The class says what the failure means for delivery:
// `invalid` and `not_sent` sent nothing, `rejected` and `flood_wait` were
// refused by Telegram, and `unknown` may have been delivered and must not be
// sent again. A request that cannot be used exits 2, a failed send 1.
//
// Calls use the client's Reliable mode: an explicit flood refusal is retried
// after Telegram's full wait (at most three attempts within two minutes); an
// ambiguous failure never is. There is no pacing gate across processes.
// Each call logs one `Telegram call` line (client=outbound) on stderr.
package cli

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"log/slog"
	"os"
	"strconv"
	"strings"
	"unicode/utf8"

	"github.com/tallesborges/zdx/apps/shared/telegram"
	"github.com/tallesborges/zdx/apps/shared/telegram/markup"
)

// Protocol is the request and reply version. Rust refuses a reply of
// another version, so a sender from another build fails clearly. Version 2
// added "silent": a version-1 sender would ignore it and send with sound.
const Protocol = 2

// TokenEnv names the environment variable that carries the bot token.
const TokenEnv = "ZDX_TELEGRAM_BOT_TOKEN"

// Telegram's limits on a message body and a caption, in characters.
const (
	maxMessageChars = 4096
	maxCaptionChars = 1024
)

const usage = `usage: zdx-go telegram <post|send-message|send-document|create-topic> < REQUEST.json

Outbound Telegram sends for zdx (zdx telegram, the Telegram tool). The bot
token comes from $ZDX_TELEGRAM_BOT_TOKEN. One JSON request on stdin, one JSON
reply on stdout.

  post           {"chat_id", "message_thread_id"?, "text", "silent"?}
  send-message   {"chat_id", "message_thread_id"?, "text", "parse_mode"?, "silent"?}
  send-document  {"chat_id", "message_thread_id"?, "path", "caption"?, "silent"?}
  create-topic   {"chat_id", "name"}

post renders Markdown text the way the bot renders a chat reply (raw HTML
shown as written) and sends it as HTML. send-message sends text raw.
"silent": true sends without sound (Telegram's disable_notification).`

// Main runs one request.
func Main(args []string) int {
	return run(args, os.Stdin, os.Stdout, os.Stderr, os.Getenv(TokenEnv), telegram.Options{})
}

type request struct {
	Protocol        int    `json:"protocol"`
	ChatID          *int64 `json:"chat_id"`
	MessageThreadID *int64 `json:"message_thread_id"`
	Text            string `json:"text"`
	ParseMode       string `json:"parse_mode"`
	Path            string `json:"path"`
	Caption         string `json:"caption"`
	Name            string `json:"name"`
	Silent          bool   `json:"silent"`
}

type replyError struct {
	Class   string `json:"class"`
	Message string `json:"message"`
}

// invalidError is a request this command refuses before any Telegram call.
type invalidError struct{ message string }

func (e *invalidError) Error() string { return e.message }

func invalidf(format string, args ...any) error {
	return &invalidError{fmt.Sprintf(format, args...)}
}

func run(args []string, stdin io.Reader, stdout, stderr io.Writer, token string, opts telegram.Options) int {
	if len(args) == 1 && (args[0] == "-h" || args[0] == "--help") {
		fmt.Fprintln(stdout, usage)
		return 0
	}
	if len(args) != 1 {
		fmt.Fprintf(stderr, "zdx-go telegram: takes one command\n%s\n", usage)
		return 2
	}
	command := args[0]
	var req request
	if err := json.NewDecoder(stdin).Decode(&req); err != nil {
		return reply(stdout, stderr, nil, invalidf("read the request: %v", err))
	}
	if req.Protocol != Protocol {
		return reply(stdout, stderr, nil, invalidf("protocol %d is not this sender's (%d)", req.Protocol, Protocol))
	}
	token = strings.TrimSpace(token)
	if token == "" {
		return reply(stdout, stderr, nil, invalidf("Telegram bot token is required ($%s)", TokenEnv))
	}
	if req.ChatID == nil {
		return reply(stdout, stderr, nil, invalidf("chat_id is required"))
	}
	if opts.Logger == nil {
		opts.Logger = slog.New(slog.NewTextHandler(stderr, nil))
	}
	opts.Name = "outbound"
	client := telegram.NewClient(token, opts).Reliable()
	ctx := context.Background()
	switch command {
	case "post":
		out, err := postMessage(ctx, client, *req.ChatID, req)
		return reply(stdout, stderr, out, err)
	case "send-message":
		out, err := sendMessage(ctx, client, *req.ChatID, req)
		return reply(stdout, stderr, out, err)
	case "send-document":
		out, err := sendDocument(ctx, client, *req.ChatID, req)
		return reply(stdout, stderr, out, err)
	case "create-topic":
		if req.Silent {
			return reply(stdout, stderr, nil, invalidf("create-topic cannot be silent: Telegram's createForumTopic has no disable_notification"))
		}
		out, err := createTopic(ctx, client, *req.ChatID, req.Name)
		return reply(stdout, stderr, out, err)
	}
	return reply(stdout, stderr, nil, invalidf("unknown command %q (expected post, send-message, send-document, or create-topic)", command))
}

func reply(stdout, stderr io.Writer, out map[string]any, err error) int {
	code := 0
	if err != nil {
		class := "invalid"
		var inv *invalidError
		if errors.As(err, &inv) {
			code = 2
		} else {
			c, _ := telegram.Classify(err)
			class = c.Label()
			code = 1
		}
		out = map[string]any{"error": replyError{Class: class, Message: err.Error()}}
	}
	out["protocol"] = Protocol
	if werr := json.NewEncoder(stdout).Encode(out); werr != nil {
		fmt.Fprintf(stderr, "zdx-go telegram: write the reply: %v\n", werr)
		return 1
	}
	return code
}

// apiParseMode maps a user-facing parse-mode name to the Bot API value ("" for
// plain text). An empty name is HTML.
func apiParseMode(name string) (string, error) {
	switch strings.ToLower(strings.TrimSpace(name)) {
	case "", "html":
		return "HTML", nil
	case "markdown":
		return "Markdown", nil
	case "markdown-v2", "markdownv2":
		return "MarkdownV2", nil
	case "plain", "none":
		return "", nil
	}
	return "", invalidf("invalid parse mode: %s (expected html, markdown, markdown-v2, or plain)", strings.TrimSpace(name))
}

func sendMessage(ctx context.Context, client *telegram.Client, chat int64, req request) (map[string]any, error) {
	text := strings.TrimSpace(req.Text)
	if text == "" {
		return nil, invalidf("text must not be empty")
	}
	if n := utf8.RuneCountInString(text); n > maxMessageChars {
		return nil, invalidf("message is %d characters; Telegram's limit is %d. Split it into several messages by section, or send a file instead", n, maxMessageChars)
	}
	mode, err := apiParseMode(req.ParseMode)
	if err != nil {
		return nil, err
	}
	msg, err := client.SendRawText(ctx, chat, text, req.MessageThreadID, mode, req.Silent)
	if err != nil {
		return nil, err
	}
	return receipt("sendMessage", chat, msg)
}

// postMessage renders Markdown with the bot's converter, in strict mode so
// raw HTML in the text is shown as written, and sends the result as HTML in
// one request. The limit applies to what Telegram counts after entities
// parsing (markup.ParsedUTF16Len: an escaped `&` is one character), not to
// the Markdown source. Nothing is split, truncated, repaired, or sent again
// as plain text: a message that does not fit is refused before any request.
func postMessage(ctx context.Context, client *telegram.Client, chat int64, req request) (map[string]any, error) {
	source := strings.TrimSpace(req.Text)
	if source == "" {
		return nil, invalidf("text must not be empty")
	}
	if strings.TrimSpace(req.ParseMode) != "" {
		return nil, invalidf("post takes Markdown and has no parse mode; send-message sends text in another format")
	}
	html := markup.ToTelegramHTMLStrict(source)
	if !markup.HasVisibleText(html) {
		return nil, invalidf("text shows nothing once formatted")
	}
	if n := markup.ParsedUTF16Len(html); n > maxMessageChars {
		return nil, invalidf("message is %d characters once formatted; Telegram's limit is %d. Split it into several messages by section, or send a file instead", n, maxMessageChars)
	}
	msg, err := client.SendRawText(ctx, chat, html, req.MessageThreadID, "HTML", req.Silent)
	if err != nil {
		return nil, err
	}
	return receipt("sendMessage", chat, msg)
}

func sendDocument(ctx context.Context, client *telegram.Client, chat int64, req request) (map[string]any, error) {
	if strings.TrimSpace(req.Path) == "" {
		return nil, invalidf("path must not be empty")
	}
	caption := strings.TrimSpace(req.Caption)
	if n := utf8.RuneCountInString(caption); n > maxCaptionChars {
		return nil, invalidf("caption is %d characters; Telegram's limit is %d. Put the detail in a separate message instead", n, maxCaptionChars)
	}
	file, err := telegram.ReadUpload(req.Path, telegram.MethodDocument)
	if err != nil {
		return nil, err
	}
	opts := telegram.MediaSend{MessageThreadID: req.MessageThreadID, PlainCaption: true, DisableNotification: req.Silent}
	if caption != "" {
		opts.Caption = &caption
	}
	msg, err := client.SendDocument(ctx, chat, file, opts)
	if err != nil {
		return nil, err
	}
	return receipt("sendDocument", chat, msg)
}

func createTopic(ctx context.Context, client *telegram.Client, chat int64, name string) (map[string]any, error) {
	name = strings.TrimSpace(name)
	if name == "" {
		return nil, invalidf("topic name must not be empty")
	}
	topic, err := client.CreateForumTopic(ctx, chat, name)
	if err != nil {
		return nil, err
	}
	return map[string]any{"chat_id": chat, "message_thread_id": topic}, nil
}

// receipt is what Telegram's answer says about one accepted send. An answer
// without a message id may still mean a delivered message, so it is an
// ambiguous failure, never a made-up id. message_thread_id is set only when
// Telegram marks the message as a forum-topic message; otherwise it names a
// reply thread.
func receipt(method string, chat int64, msg *telegram.Message) (map[string]any, error) {
	if msg == nil || msg.ID <= 0 {
		return nil, &telegram.TransportError{Method: method, Stage: telegram.Ambiguous, Detail: "accepted, but the answer has no message_id"}
	}
	var topic *int64
	if msg.IsTopicMessage {
		topic = msg.ThreadID
	}
	out := map[string]any{"chat_id": chat, "message_thread_id": topic, "message_id": msg.ID, "url": nil}
	if url, ok := messageLink(chat, topic, msg.ID); ok {
		out["url"] = url
	}
	return out, nil
}

// messageLink is the t.me/c link to one message in a supergroup:
// https://t.me/c/<internal_id>/<topic_id>/<message_id> inside a forum
// topic, https://t.me/c/<internal_id>/<message_id> otherwise. Supergroup
// ids carry the -100 prefix such links omit; private chats and basic groups
// have no such link.
func messageLink(chat int64, topic *int64, messageID int64) (string, bool) {
	internal, ok := strings.CutPrefix(strconv.FormatInt(chat, 10), "-100")
	if !ok || internal == "" || messageID <= 0 {
		return "", false
	}
	id := strconv.FormatInt(messageID, 10)
	if topic != nil && *topic > 0 {
		return "https://t.me/c/" + internal + "/" + strconv.FormatInt(*topic, 10) + "/" + id, true
	}
	return "https://t.me/c/" + internal + "/" + id, true
}
