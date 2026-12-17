package ui

import (
	"context"
	"errors"
	"strings"
	"testing"

	tea "charm.land/bubbletea/v2"

	"github.com/tallesborges/zdx/apps/monitor/internal/data"
	"github.com/tallesborges/zdx/apps/shared/service"
)

type evalFake struct {
	*fake
	state service.EvalState
	err   error
}

func (f *evalFake) Services(context.Context) (data.ServiceStatus, error) {
	return data.ServiceStatus{Services: []data.ServiceState{{Service: "bot", Status: "stopped"}}, Eval: f.state}, nil
}

func (f *evalFake) ControlEval(_ context.Context, seen service.EvalState) (service.EvalState, error) {
	f.count(seen.Action())
	if f.err == nil {
		if seen.Status == "stopped" {
			f.state = service.EvalState{Status: "running", PID: 101, Browser: "manual"}
		} else {
			f.state = service.EvalState{Status: "stopped"}
		}
	}
	return f.state, f.err
}

func TestOnlyEvalHasConfirmedServiceControls(t *testing.T) {
	t.Parallel()
	f := &evalFake{fake: &fake{}, state: service.EvalState{Status: "stopped"}}
	m, _ := newModel(t, f.fake)
	m.backend = f
	press(m, key("3"))
	press(m, special(tea.KeyEnter))
	if m.eval.confirm != nil || !strings.Contains(plain(m), "start Eval") {
		t.Fatal(plain(m))
	}
	press(m, key("e"))
	press(m, special(tea.KeyEscape))
	press(m, key("y"))
	if m.eval.confirm != nil || f.n("start") != 0 {
		t.Fatal("canceled confirmation launched Eval")
	}
	press(m, special(tea.KeyEnter))
	if !strings.Contains(plain(m), "Start Eval and open") {
		t.Fatal(plain(m))
	}
	_, cmd := m.Update(key("y"))
	press(m, key("e"))
	if cmd == nil || m.eval.confirm != nil || f.n("start") != 0 || !strings.Contains(plain(m), "Starting Eval") {
		t.Fatal("action was not async or allowed a duplicate")
	}
	pump(m, cmd)
	if f.n("start") != 1 || !strings.Contains(plain(m), "open.html") {
		t.Fatal(plain(m))
	}
	press(m, key("e"))
	f.state.PID++
	m.fetch[keyServices].force = true
	pump(m, m.refresh(m.now()))
	press(m, key("y"))
	if m.eval.confirm != nil || f.n("stop") != 0 || !strings.Contains(plain(m), "Eval changed") {
		t.Fatal("confirmation followed a replacement process")
	}
	press(m, key("e"))
	f.state.Busy = true
	m.fetch[keyServices].force = true
	pump(m, m.refresh(m.now()))
	press(m, key("y"))
	if m.eval.confirm != nil || f.n("stop") != 0 || !strings.Contains(plain(m), "busy") {
		t.Fatal(plain(m))
	}
	f.state.Busy = false
	press(m, key("r"))
	f.err = errors.New("cannot stop Eval")
	press(m, key("e"))
	press(m, key("y"))
	if !strings.Contains(plain(m), "cannot stop Eval") {
		t.Fatal(plain(m))
	}
	f.err = nil
	press(m, key("e"))
	press(m, key("y"))
	if f.n("stop") != 2 || m.services.Eval.Status != "stopped" {
		t.Fatal(plain(m))
	}
}
