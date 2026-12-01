package secret

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"net/url"
	"strings"
	"sync"
	"time"

	"github.com/tallesborges/zdx/apps/shared/protocol"
)

// cdpClient is a DevTools Protocol connection to the browser endpoint,
// with flat sessions for page and frame targets. Events are ignored.
type cdpClient struct {
	ws    *wsConn
	mu    sync.Mutex
	next  int64
	waits map[int64]chan cdpReply
	done  chan struct{}
	err   error
}

type cdpReply struct {
	ID     int64           `json:"id"`
	Result json.RawMessage `json:"result"`
	Error  *struct {
		Code    int    `json:"code"`
		Message string `json:"message"`
	} `json:"error"`
}

// cdpError is a DevTools error answer.
type cdpError struct {
	Method  string
	Message string
}

func (e *cdpError) Error() string { return e.Method + ": " + e.Message }

// browserSocket resolves --cdp to the browser's DevTools socket: a ws://
// URL as is, or an http://127.0.0.1:PORT endpoint through /json/version.
// Only loopback endpoints are accepted: the values must not leave the
// machine on their way to the browser.
func browserSocket(ctx context.Context, endpoint string) (string, error) {
	u, err := url.Parse(endpoint)
	if err != nil || u.Host == "" {
		return "", fmt.Errorf("--cdp %q is not a URL", endpoint)
	}
	if !protocol.LoopbackHost(u.Hostname()) {
		return "", fmt.Errorf("--cdp %q is not on this machine (use 127.0.0.1)", endpoint)
	}
	switch u.Scheme {
	case "ws":
		return endpoint, nil
	case "http":
	default:
		return "", fmt.Errorf("--cdp %q must be http://127.0.0.1:PORT or a ws:// URL", endpoint)
	}
	client := &http.Client{Timeout: 5 * time.Second, Transport: &http.Transport{Proxy: nil}}
	req, err := http.NewRequestWithContext(ctx, http.MethodGet, strings.TrimRight(endpoint, "/")+"/json/version", nil)
	if err != nil {
		return "", err
	}
	resp, err := client.Do(req)
	if err != nil {
		return "", fmt.Errorf("browser DevTools endpoint %s: %w", endpoint, err)
	}
	defer resp.Body.Close()
	var version struct {
		WebSocket string `json:"webSocketDebuggerUrl"`
	}
	if err := json.NewDecoder(io.LimitReader(resp.Body, 1<<20)).Decode(&version); err != nil || version.WebSocket == "" {
		return "", fmt.Errorf("browser DevTools endpoint %s: no webSocketDebuggerUrl", endpoint)
	}
	ws, err := url.Parse(version.WebSocket)
	if err != nil || !protocol.LoopbackHost(ws.Hostname()) {
		return "", fmt.Errorf("browser DevTools socket %q is not on this machine", version.WebSocket)
	}
	return version.WebSocket, nil
}

func connectCDP(ctx context.Context, endpoint string) (*cdpClient, error) {
	socket, err := browserSocket(ctx, endpoint)
	if err != nil {
		return nil, err
	}
	ws, err := dialWS(ctx, socket)
	if err != nil {
		return nil, err
	}
	c := &cdpClient{ws: ws, waits: map[int64]chan cdpReply{}, done: make(chan struct{})}
	go c.read()
	return c, nil
}

func (c *cdpClient) read() {
	for {
		msg, err := c.ws.readMessage()
		if err != nil {
			c.mu.Lock()
			c.err = err
			close(c.done)
			c.mu.Unlock()
			return
		}
		var r cdpReply
		if json.Unmarshal(msg, &r) != nil || r.ID == 0 {
			continue
		}
		c.mu.Lock()
		ch := c.waits[r.ID]
		delete(c.waits, r.ID)
		c.mu.Unlock()
		if ch != nil {
			ch <- r
		}
	}
}

func (c *cdpClient) close() { _ = c.ws.close() }

// call sends one command; params is marshaled, out (when not nil) gets the
// result.
func (c *cdpClient) call(ctx context.Context, session, method string, params, out any) error {
	if params == nil {
		params = struct{}{}
	}
	p, err := json.Marshal(params)
	if err != nil {
		return err
	}
	return c.callRaw(ctx, session, method, p, out)
}

// callRaw sends params as given and clears the message buffer after the
// write (params may carry a secret value; the caller clears its own copy).
func (c *cdpClient) callRaw(ctx context.Context, session, method string, params []byte, out any) error {
	c.mu.Lock()
	select {
	case <-c.done:
		err := c.err
		c.mu.Unlock()
		return fmt.Errorf("browser connection closed: %w", err)
	default:
	}
	c.next++
	id := c.next
	ch := make(chan cdpReply, 1)
	c.waits[id] = ch
	c.mu.Unlock()

	msg := make([]byte, 0, 96+len(session)+len(method)+len(params))
	msg = append(msg, `{"id":`...)
	msg = fmt.Appendf(msg, "%d", id)
	if session != "" {
		msg = append(msg, `,"sessionId":`...)
		msg = appendJSONString(msg, []byte(session))
	}
	msg = append(msg, `,"method":`...)
	msg = appendJSONString(msg, []byte(method))
	msg = append(msg, `,"params":`...)
	msg = append(msg, params...)
	msg = append(msg, '}')
	err := c.ws.writeText(msg)
	clear(msg)
	if err != nil {
		c.forget(id)
		return err
	}
	timeout := time.NewTimer(30 * time.Second)
	defer timeout.Stop()
	select {
	case r := <-ch:
		if r.Error != nil {
			return &cdpError{Method: method, Message: r.Error.Message}
		}
		if out != nil {
			return json.Unmarshal(r.Result, out)
		}
		return nil
	case <-c.done:
		return fmt.Errorf("%s: browser connection closed", method)
	case <-ctx.Done():
		c.forget(id)
		return ctx.Err()
	case <-timeout.C:
		c.forget(id)
		return fmt.Errorf("%s: the browser did not answer", method)
	}
}

func (c *cdpClient) forget(id int64) {
	c.mu.Lock()
	delete(c.waits, id)
	c.mu.Unlock()
}

// appendJSONString appends s as a JSON string without making a Go string
// of it.
func appendJSONString(dst, s []byte) []byte {
	const hex = "0123456789abcdef"
	dst = append(dst, '"')
	for _, b := range s {
		switch {
		case b == '"' || b == '\\':
			dst = append(dst, '\\', b)
		case b < 0x20:
			dst = append(dst, '\\', 'u', '0', '0', hex[b>>4], hex[b&0xf])
		default:
			dst = append(dst, b)
		}
	}
	return append(dst, '"')
}

var errNotFound = errors.New("not found")
