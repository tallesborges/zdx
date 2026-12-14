//go:build unix

package coordinator

import (
	"encoding/json"
	"os"
	"strconv"
)

// SteerLine is one line of a turn's steer file, as Rust reads it
// (zdx_engine::core::steer: seq, text, and the id and sender it reports
// back in user_message_injected).
type SteerLine struct {
	Seq    uint64 `json:"seq"`
	Text   string `json:"text"`
	ID     string `json:"id"`
	Source string `json:"source"`
}

// steer is a message admitted into a running turn, kept as an input like
// any other until its turn is saved.
type steer struct {
	q        *queued
	injected bool
}

// steerLine is q's line in the running turn's steer file: a user's
// message (source user), or a worker's result (source worker_update, Rust
// SOURCE_WORKER_UPDATE).
func steerLine(seq uint64, q *queued) []byte {
	source := "user"
	if q.kind == "worker_update" {
		source = "worker_update"
	}
	data, _ := json.Marshal(SteerLine{Seq: seq, Text: q.turn.Text, ID: strconv.FormatUint(q.id, 10), Source: source})
	return append(data, '\n')
}

// appendSteer appends one whole line to the steer file; the runner reads
// complete lines only. unsent reports that nothing of it can have reached
// the file (it could not be opened, or nothing was written); after any
// other error the line may be there.
func appendSteer(path string, line []byte) (unsent bool, err error) {
	f, err := os.OpenFile(path, os.O_WRONLY|os.O_APPEND, 0o600)
	if err != nil {
		return true, err
	}
	n, err := f.Write(line)
	if cerr := f.Close(); err == nil {
		err = cerr
	}
	return err != nil && n == 0, err
}

// admitSteer adds q to the thread's running turn when that turn takes
// steers, and reports whether it did (s.mu held). Until the runner's steer
// file exists, the line waits and is written when it does. The input is
// kept as steered before its line can reach the runner: after a stop, its
// message may be in the thread although no attempt of its own started.
func (s *Server) admitSteer(th *threadState, q *queued) bool {
	r := th.running
	if r == nil || !r.steerOpen {
		return false
	}
	before := q.input
	q.input.Steered, q.input.UpdatedAt = true, now()
	if save(s.Home, q.input) != nil {
		q.input = before
		return false
	}
	r.steerSeq++
	line := steerLine(r.steerSeq, q)
	if r.steerPath == "" {
		r.pendingSteers = append(r.pendingSteers, line)
	} else if unsent, err := appendSteer(r.steerPath, line); err != nil {
		// The file may hold a partial line now: write nothing more to it.
		r.steerOpen = false
		if unsent {
			r.steerSeq--
			q.input = before
			_ = save(s.Home, q.input)
			return false
		}
		// The line may be there: the steer is the turn's, settled at its
		// end (never also queued now).
	}
	r.steers = append(r.steers, &steer{q: q})
	// Admitted, a peer-caused steer marks the turn at once (conservative);
	// a user's words count only once the runner reports them read
	// (user_message_injected).
	r.peer = r.peer || q.peer
	return true
}

// steerFile records the running turn's steer file and writes the steers
// that waited for it (s.mu held). A write that fails closes the turn to
// steers: a steer the runner never read is not reported, so it runs as the
// next turn.
func (r *running) steerFile(path string) {
	r.steerPath = path
	for _, line := range r.pendingSteers {
		if _, err := appendSteer(path, line); err != nil {
			r.steerOpen = false
			break
		}
	}
	r.pendingSteers = nil
}

// settleSteers ends the steers of a turn that just ended (s.mu held): a
// steer the runner reported is part of the
// turn, and its input goes once the turn is saved (a turn whose runner
// stopped first keeps it ambiguous: it may be saved, and is never sent
// again on its own). An unreported steer is dropped when the cancel
// cleared the queue, and a user's one when the turn was cancelled; else it
// runs as the next turn, in arrival order (a worker result then joins the
// worker results waiting there). Returns the dropped input ids.
func (s *Server) settleSteers(th *threadState, r *running, out Outcome, reported bool) []uint64 {
	saved := out.Result == Saved || (reported && out.Result == Recorded)
	var dropped []uint64
	for _, st := range r.steers {
		switch {
		case st.injected && saved:
			_ = remove(s.Home, st.q.input.ID)
		case st.injected:
			keep(st.q.turn, st.q.input, StateAmbiguous, "it was added to a turn whose runner stopped before the turn was saved")
		case r.dropSteers || (r.cancelled && st.q.kind != "worker_update"):
			dropped = append(dropped, st.q.id)
			_ = remove(s.Home, st.q.input.ID)
		default:
			// A runner that reported its outcome reported every steer it
			// added, so this one was never read: kept as not steered, so a
			// stop before it runs leaves it not_started, not ambiguous.
			if reported && st.q.input.Steered {
				unread := st.q.input
				unread.Steered, unread.UpdatedAt = false, now()
				// A failed save keeps it steered: ambiguous after a stop,
				// never sent again on its own.
				if save(s.Home, unread) == nil {
					st.q.input = unread
				}
			}
			at := len(th.queue)
			for i, waiting := range th.queue {
				if waiting.id > st.q.id {
					at = i
					break
				}
			}
			th.queue = append(th.queue[:at], append([]*queued{st.q}, th.queue[at:]...)...)
		}
	}
	r.steers = nil
	return dropped
}
