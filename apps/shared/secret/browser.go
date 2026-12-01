package secret

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"net/url"
	"strings"
	"time"

	"github.com/tallesborges/zdx/apps/shared/protocol"
)

// browser is one helper's view of the browser: the page and frame targets,
// each attached once with a flat session.
type browser struct {
	c        *cdpClient
	targets  []target
	sessions map[string]string
	// worlds are the isolated worlds made so far, by session, frame and
	// loader (a navigation drops a frame's worlds).
	worlds map[string]int64
}

type target struct {
	ID       string `json:"targetId"`
	Type     string `json:"type"`
	Title    string `json:"title"`
	URL      string `json:"url"`
	ParentID string `json:"parentId"`
}

type frame struct {
	ID       string `json:"id"`
	ParentID string `json:"parentId"`
	URL      string `json:"url"`
	Origin   string `json:"securityOrigin"`
	LoaderID string `json:"loaderId"`
}

type frameTree struct {
	Frame    frame       `json:"frame"`
	Children []frameTree `json:"childFrames"`
}

// element is one field or button the helper found. Its page and frame
// origins come from the browser, never from page script.
type element struct {
	target   target
	session  string
	frame    frame
	page     target
	topFrame frame
	backend  int64
	meta     elementMeta
}

// elementMeta is what page script reports about the element, read in an
// isolated world.
type elementMeta struct {
	Tag          string `json:"tag"`
	Type         string `json:"type"`
	Role         string `json:"role"`
	Label        string `json:"label"`
	Autocomplete string `json:"autocomplete"`
	Disabled     bool   `json:"disabled"`
	ReadOnly     bool   `json:"readOnly"`
	Hidden       bool   `json:"hidden"`
}

const isolatedWorld = "zdx-secret"

func openBrowser(ctx context.Context, endpoint string) (*browser, error) {
	c, err := connectCDP(ctx, endpoint)
	if err != nil {
		return nil, err
	}
	b := &browser{c: c, sessions: map[string]string{}, worlds: map[string]int64{}}
	var res struct {
		Targets []target `json:"targetInfos"`
	}
	if err := c.call(ctx, "", "Target.getTargets", nil, &res); err != nil {
		c.close()
		return nil, err
	}
	for _, t := range res.Targets {
		if t.Type == "page" || t.Type == "iframe" {
			b.targets = append(b.targets, t)
		}
	}
	return b, nil
}

func (b *browser) close() {
	for _, s := range b.sessions {
		_ = b.c.call(context.Background(), "", "Target.detachFromTarget", map[string]any{"sessionId": s}, nil)
	}
	b.c.close()
}

func (b *browser) session(ctx context.Context, t target) (string, error) {
	if s, ok := b.sessions[t.ID]; ok {
		return s, nil
	}
	var res struct {
		SessionID string `json:"sessionId"`
	}
	if err := b.c.call(ctx, "", "Target.attachToTarget", map[string]any{"targetId": t.ID, "flatten": true}, &res); err != nil {
		return "", err
	}
	b.sessions[t.ID] = res.SessionID
	return res.SessionID, nil
}

func (b *browser) frames(ctx context.Context, session string) ([]frame, error) {
	var res struct {
		Tree frameTree `json:"frameTree"`
	}
	if err := b.c.call(ctx, session, "Page.getFrameTree", nil, &res); err != nil {
		return nil, err
	}
	var out []frame
	var walk func(t frameTree)
	walk = func(t frameTree) {
		out = append(out, t.Frame)
		for _, c := range t.Children {
			walk(c)
		}
	}
	walk(res.Tree)
	return out, nil
}

// pageOf follows an iframe target's parents to its page.
func (b *browser) pageOf(t target) (target, bool) {
	for range 16 {
		if t.Type == "page" {
			return t, true
		}
		found := false
		for _, p := range b.targets {
			if p.ID == t.ParentID {
				t, found = p, true
				break
			}
		}
		if !found {
			return target{}, false
		}
	}
	return target{}, false
}

// find returns every element that matches selector, in every frame of
// every page (topOnly: main frames of pages only).
func (b *browser) find(ctx context.Context, selector string, topOnly bool) ([]element, error) {
	var found []element
	for _, t := range b.targets {
		if topOnly && t.Type != "page" {
			continue
		}
		page, ok := b.pageOf(t)
		if !ok {
			continue
		}
		s, err := b.session(ctx, t)
		if err != nil {
			return nil, err
		}
		frames, err := b.frames(ctx, s)
		if err != nil {
			return nil, err
		}
		var top frame
		if t.Type == "page" {
			top = frames[0]
		} else {
			ps, err := b.session(ctx, page)
			if err != nil {
				return nil, err
			}
			pf, err := b.frames(ctx, ps)
			if err != nil {
				return nil, err
			}
			top = pf[0]
		}
		for i, f := range frames {
			if topOnly && i > 0 {
				break
			}
			nodes, err := b.query(ctx, s, f, selector)
			if err != nil {
				return nil, err
			}
			for _, n := range nodes {
				found = append(found, element{target: t, session: s, frame: f, page: page, topFrame: top, backend: n.backend, meta: n.meta})
			}
		}
	}
	return found, nil
}

type queried struct {
	backend int64
	meta    elementMeta
}

// describeJS reads an element's facts. It runs in the isolated world, so
// page script cannot replace the functions it calls.
const describeJS = `function () {
  const el = this;
  const text = (s) => String(s || "").replace(/\s+/g, " ").trim().slice(0, 120);
  let label = "";
  if (el.labels && el.labels.length) label = text(el.labels[0].textContent);
  if (!label) label = text(el.getAttribute("aria-label"));
  if (!label) {
    const by = el.getAttribute("aria-labelledby");
    if (by) label = text(by.split(/\s+/).map((id) => { const n = el.ownerDocument.getElementById(id); return n ? n.textContent : ""; }).join(" "));
  }
  if (!label) label = text(el.getAttribute("placeholder"));
  if (!label) label = text(el.textContent || el.value);
  if (!label) label = text(el.getAttribute("name") || el.id);
  const style = el.ownerDocument.defaultView.getComputedStyle(el);
  return {
    tag: el.tagName, type: (el.getAttribute("type") || "").toLowerCase(), role: el.getAttribute("role") || "",
    label, autocomplete: el.getAttribute("autocomplete") || "",
    disabled: !!el.disabled, readOnly: !!el.readOnly,
    hidden: el.type === "hidden" || style.display === "none" || style.visibility === "hidden",
  };
}`

// world is the frame's isolated world for this helper.
func (b *browser) world(ctx context.Context, session string, f frame) (int64, error) {
	key := session + "/" + f.ID + "/" + f.LoaderID
	if id, ok := b.worlds[key]; ok {
		return id, nil
	}
	var world struct {
		ContextID int64 `json:"executionContextId"`
	}
	if err := b.c.call(ctx, session, "Page.createIsolatedWorld", map[string]any{"frameId": f.ID, "worldName": isolatedWorld}, &world); err != nil {
		return 0, err
	}
	b.worlds[key] = world.ContextID
	return world.ContextID, nil
}

func (b *browser) query(ctx context.Context, session string, f frame, selector string) ([]queried, error) {
	contextID, err := b.world(ctx, session, f)
	if err != nil {
		return nil, err
	}
	sel, _ := json.Marshal(selector)
	var list struct {
		Result struct {
			ObjectID string `json:"objectId"`
		} `json:"result"`
		Exception json.RawMessage `json:"exceptionDetails"`
	}
	expr := "Array.from(document.querySelectorAll(" + string(sel) + "))"
	if err := b.c.call(ctx, session, "Runtime.evaluate", map[string]any{"expression": expr, "contextId": contextID}, &list); err != nil {
		return nil, err
	}
	if len(list.Exception) > 0 && string(list.Exception) != "null" {
		return nil, fmt.Errorf("selector %s is not valid", selector)
	}
	defer b.release(session, list.Result.ObjectID)
	var props struct {
		Result []struct {
			Name  string `json:"name"`
			Value struct {
				ObjectID string `json:"objectId"`
			} `json:"value"`
		} `json:"result"`
	}
	if err := b.c.call(ctx, session, "Runtime.getProperties", map[string]any{"objectId": list.Result.ObjectID, "ownProperties": true}, &props); err != nil {
		return nil, err
	}
	var out []queried
	for _, p := range props.Result {
		if p.Value.ObjectID == "" || p.Name == "length" || p.Name == "__proto__" {
			continue
		}
		var node struct {
			Node struct {
				Backend int64 `json:"backendNodeId"`
			} `json:"node"`
		}
		if err := b.c.call(ctx, session, "DOM.describeNode", map[string]any{"objectId": p.Value.ObjectID}, &node); err != nil {
			return nil, err
		}
		var meta struct {
			Result struct {
				Value elementMeta `json:"value"`
			} `json:"result"`
		}
		if err := b.c.call(ctx, session, "Runtime.callFunctionOn", map[string]any{"objectId": p.Value.ObjectID, "functionDeclaration": describeJS, "returnByValue": true}, &meta); err != nil {
			return nil, err
		}
		out = append(out, queried{backend: node.Node.Backend, meta: meta.Result.Value})
		b.release(session, p.Value.ObjectID)
	}
	return out, nil
}

func (b *browser) release(session, objectID string) {
	if objectID != "" {
		_ = b.c.call(context.Background(), session, "Runtime.releaseObject", map[string]any{"objectId": objectID}, nil)
	}
}

// resolve gives the element's node an object in the isolated world of its
// frame, or errNotFound once the node is gone.
func (b *browser) resolve(ctx context.Context, e element) (string, error) {
	contextID, err := b.world(ctx, e.session, e.frame)
	if err != nil {
		return "", errNotFound
	}
	var res struct {
		Object struct {
			ObjectID string `json:"objectId"`
		} `json:"object"`
	}
	if err := b.c.call(ctx, e.session, "DOM.resolveNode", map[string]any{"backendNodeId": e.backend, "executionContextId": contextID}, &res); err != nil || res.Object.ObjectID == "" {
		return "", errNotFound
	}
	return res.Object.ObjectID, nil
}

// fn runs a function on the element in the isolated world and returns its
// boolean result.
func (b *browser) fn(ctx context.Context, e element, objectID, js string) (bool, error) {
	var res struct {
		Result struct {
			Value bool `json:"value"`
		} `json:"result"`
		Exception json.RawMessage `json:"exceptionDetails"`
	}
	if err := b.c.call(ctx, e.session, "Runtime.callFunctionOn", map[string]any{"objectId": objectID, "functionDeclaration": js, "returnByValue": true}, &res); err != nil {
		return false, err
	}
	if len(res.Exception) > 0 && string(res.Exception) != "null" {
		return false, errors.New("the page refused the action")
	}
	return res.Result.Value, nil
}

// unchanged checks, right before a fill, that the element's frame and page
// still show the origins the user approved, and that the node is still in
// the page.
func (b *browser) unchanged(ctx context.Context, e element) (string, error) {
	frames, err := b.frames(ctx, e.session)
	if err != nil {
		return "", err
	}
	ok := false
	for _, f := range frames {
		if f.ID == e.frame.ID && f.Origin == e.frame.Origin && f.LoaderID == e.frame.LoaderID {
			ok = true
		}
	}
	if !ok {
		return "", errors.New("origin_changed: the field's frame navigated after the request")
	}
	if e.page.ID != e.target.ID {
		ps, err := b.session(ctx, e.page)
		if err != nil {
			return "", err
		}
		pf, err := b.frames(ctx, ps)
		if err != nil {
			return "", err
		}
		if pf[0].Origin != e.topFrame.Origin || pf[0].LoaderID != e.topFrame.LoaderID {
			return "", errors.New("origin_changed: the page navigated after the request")
		}
	} else if frames[0].Origin != e.topFrame.Origin || frames[0].LoaderID != e.topFrame.LoaderID {
		return "", errors.New("origin_changed: the page navigated after the request")
	}
	obj, err := b.resolve(ctx, e)
	if err != nil {
		return "", errors.New("node_detached: the field left the page after the request")
	}
	return obj, nil
}

const focusJS = `function () {
  if (!this.isConnected) return false;
  this.focus();
  if (typeof this.select === "function") this.select();
  return this.ownerDocument.activeElement === this;
}`

const hasValueJS = `function () { return this.isConnected && typeof this.value === "string" && this.value.length > 0; }`

// clearJS empties a field the way a user would, so the page's state
// follows.
const clearJS = `function () {
  if (!this.isConnected || typeof this.value !== "string" || this.value === "") return false;
  const desc = Object.getOwnPropertyDescriptor(Object.getPrototypeOf(this), "value");
  if (desc && desc.set) desc.set.call(this, ""); else this.value = "";
  this.dispatchEvent(new Event("input", { bubbles: true }));
  this.dispatchEvent(new Event("change", { bubbles: true }));
  return true;
}`

const untagJS = `function () { this.removeAttribute("data-zdx-secret"); return true; }`

// insert types value into the focused element of the element's target.
// The message is built without a Go string of the value and cleared.
func (b *browser) insert(ctx context.Context, e element, value []byte) error {
	params := make([]byte, 0, len(value)+16)
	params = append(params, `{"text":`...)
	params = appendJSONString(params, value)
	params = append(params, '}')
	err := b.c.callRaw(ctx, e.session, "Input.insertText", params, nil)
	clear(params)
	return err
}

// click presses the element: a trusted mouse click at its center on a
// page target, the element's own click() inside an out-of-process frame.
func (b *browser) click(ctx context.Context, e element, objectID string) error {
	_ = b.c.call(ctx, e.session, "DOM.scrollIntoViewIfNeeded", map[string]any{"backendNodeId": e.backend}, nil)
	if e.target.Type == "page" {
		var box struct {
			Model struct {
				Content []float64 `json:"content"`
			} `json:"model"`
		}
		if err := b.c.call(ctx, e.session, "DOM.getBoxModel", map[string]any{"backendNodeId": e.backend}, &box); err == nil && len(box.Model.Content) == 8 {
			q := box.Model.Content
			x, y := (q[0]+q[2]+q[4]+q[6])/4, (q[1]+q[3]+q[5]+q[7])/4
			for _, kind := range []string{"mouseMoved", "mousePressed", "mouseReleased"} {
				p := map[string]any{"type": kind, "x": x, "y": y, "button": "left", "clickCount": 1}
				if kind == "mouseMoved" {
					p["button"] = "none"
				}
				if err := b.c.call(ctx, e.session, "Input.dispatchMouseEvent", p, nil); err != nil {
					return err
				}
			}
			return nil
		}
	}
	_, err := b.fn(ctx, e, objectID, `function () { this.click(); return true; }`)
	return err
}

// settle waits until the filled fields leave the page, the page navigates,
// or the wait ends.
func (b *browser) settle(ctx context.Context, fields []element, wait time.Duration) {
	deadline := time.Now().Add(wait)
	for time.Now().Before(deadline) {
		select {
		case <-ctx.Done():
			return
		case <-time.After(250 * time.Millisecond):
		}
		gone := true
		for _, e := range fields {
			if _, err := b.unchanged(ctx, e); err == nil {
				gone = false
				break
			}
		}
		if gone {
			return
		}
	}
}

// pageURL is a page's origin and path, without query or fragment (a query
// may carry tokens; a GET form may even carry the value).
func pageURL(raw string) string {
	u, err := url.Parse(raw)
	if err != nil || u.Host == "" {
		return ""
	}
	return u.Scheme + "://" + strings.ToLower(u.Host) + u.EscapedPath()
}

// secureOrigin is protocol.SecretOrigin on a frame's origin.
func secureOrigin(origin string) (string, bool) {
	o, err := protocol.SecretOrigin(origin)
	return o, err == nil && o == origin
}
