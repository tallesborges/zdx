//go:build unix

package coordinator

import (
	"context"
	"encoding/json"
	"net"
	"strconv"
	"sync"
	"time"
)

// The artifact and monitor views are built by the runner (`thread-op`,
// the engine service's view functions), one process per request. What the
// engine service keeps in its process for them is kept here instead:
//
//   - ImageReads: at most this many artifact_canonical requests read an
//     original at once (Rust view_bodies/artifacts.rs IMAGE_READS); the
//     rest wait for a slot within their budget. Each reads up to 25 MiB
//     and returns a base64 copy.
//   - UsageCacheTTL: a usage_report is answered from a reply at most this
//     old (Rust view_bodies/monitor.rs MONITOR_CACHE_TTL), one per window;
//     one lock is held across a build, so concurrent requests share one
//     usage sync. A reply with a config_error is not kept.
//
// Not kept: Rust's artifact version hashes (each artifact_version hashes
// the file again) and its in-process image normalization slot (the
// runner's own; ImageReads bounds the processes). Active agents come from
// the run markers on disk, which every runner and worker process writes.
const (
	ImageReads    = 2
	UsageCacheTTL = 30 * time.Second
)

// artifactViews and monitorViews are the views of the artifact_views and
// monitor_views capabilities.
var (
	artifactViews = map[string]bool{"artifacts_list": true, "artifact_resolve": true, "artifact_version": true, "artifact_canonical": true}
	monitorViews  = map[string]bool{"monitor_snapshot": true, "active_agents": true, "workspaces": true, "usage_report": true, "usage_request": true}
)

// viewState is the in-process state of the runner-built views.
type viewState struct {
	once       sync.Once
	imageReads chan struct{}
	usageMu    sync.Mutex
	usage      map[string]cachedReply
}

type cachedReply struct {
	at    time.Time
	reply []byte
}

func (v *viewState) init() {
	v.once.Do(func() {
		v.imageReads = make(chan struct{}, ImageReads)
		v.usage = map[string]cachedReply{}
	})
}

// viewOp answers an artifact or monitor view through the runner, with the
// bounds above.
func (s *Server) viewOp(ctx context.Context, conn net.Conn, op string, line []byte) {
	s.views.init()
	switch op {
	case "artifact_canonical":
		select {
		case s.views.imageReads <- struct{}{}:
		case <-ctx.Done():
			// The engine service answers busy when no copy could be made
			// in time.
			write(conn, errorReply("busy", "Image previews are unavailable"))
			return
		}
		defer func() { <-s.views.imageReads }()
	case "usage_report":
		s.usageReport(ctx, conn, line)
		return
	}
	s.threadOp(ctx, conn, line)
}

// usageReport answers a usage_report from the cache of its window, else
// builds it through the runner under the cache lock.
func (s *Server) usageReport(ctx context.Context, conn net.Conn, line []byte) {
	var req struct {
		Days *json.Number `json:"days"`
	}
	_ = json.Unmarshal(line, &req)
	key := "default"
	if req.Days != nil {
		key = req.Days.String()
	}
	if n, err := strconv.ParseUint(key, 10, 32); key != "default" && (err != nil || n == 0) {
		// Refused by the runner; not worth a cache slot.
		s.threadOp(ctx, conn, line)
		return
	}
	s.views.usageMu.Lock()
	defer s.views.usageMu.Unlock()
	if c, ok := s.views.usage[key]; ok && time.Since(c.at) < UsageCacheTTL {
		writeLine(conn, c.reply)
		return
	}
	reply, err := s.runThreadOp(ctx, line, nil, false)
	if err != nil {
		write(conn, errorReply("internal", "%v", err))
		return
	}
	var answer struct {
		Reply string `json:"reply"`
		Body  struct {
			ConfigError *string `json:"config_error"`
		} `json:"body"`
	}
	if json.Unmarshal(reply, &answer) == nil && answer.Reply == "view" && answer.Body.ConfigError == nil {
		s.views.usage[key] = cachedReply{at: time.Now(), reply: reply}
	}
	writeLine(conn, reply)
}

func writeLine(conn net.Conn, line []byte) {
	_ = conn.SetWriteDeadline(time.Now().Add(10 * time.Second))
	_, _ = conn.Write(append(append([]byte(nil), line...), '\n'))
}
