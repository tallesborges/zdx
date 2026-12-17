package service

import (
	"bufio"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"net"
	"os"
	"path/filepath"
	"strings"
	"syscall"
	"testing"
	"time"
)

func TestEvalStatusRequiresPrivateStoreAndLiveOwner(t *testing.T) {
	t.Parallel()
	h, _ := testHost(t)
	ctx := context.Background()
	dir := filepath.Join(h.Home, ".zdx-eval")
	if s, err := h.EvalStatus(ctx); err != nil || s.Status != "stopped" {
		t.Fatal(s, err)
	}
	if _, err := os.Stat(dir); !os.IsNotExist(err) {
		t.Fatal("status created an Eval store")
	}
	long := *h
	long.Home = filepath.Join(dir, strings.Repeat("a", 110))
	if _, err := long.StartEval(ctx, "", 0, true); err == nil || !strings.Contains(err.Error(), "too long") {
		t.Fatal("unreachable detached instance", err)
	}
	if err := os.Symlink(h.ZdxHome, dir); err != nil {
		t.Fatal(err)
	}
	if s, err := h.EvalStatus(ctx); !errors.Is(err, errEvalUnknown) || s.Action() != "" {
		t.Fatal(s, err)
	}
}

func TestEvalStopPinsInstanceAndRechecksBusy(t *testing.T) {
	t.Parallel()
	h, _ := testHost(t)
	ctx := context.Background()
	dir := filepath.Join(h.Home, ".zdx-eval")
	if err := os.Mkdir(dir, 0o700); err != nil {
		t.Fatal(err)
	}
	file, err := os.Open(dir)
	if err != nil {
		t.Fatal(err)
	}
	defer file.Close()
	if err := syscall.Flock(int(file.Fd()), syscall.LOCK_EX|syscall.LOCK_NB); err != nil {
		t.Fatal(err)
	}
	if s, err := h.EvalStatus(ctx); !errors.Is(err, errEvalUnknown) || s.Status != "unknown" {
		t.Fatal("locked without a controller", s, err)
	}
	ln, err := net.Listen("unix", filepath.Join(dir, "ctl"))
	if err != nil {
		t.Fatal(err)
	}
	defer ln.Close()
	id := strings.Repeat("a", 32)
	received := make(chan string, 3)
	go func() {
		for range 3 {
			conn, err := ln.Accept()
			if err != nil {
				return
			}
			conn.SetDeadline(time.Now().Add(2 * time.Second))
			fmt.Fprintf(conn, `{"protocol":1,"instance":"%s","pid":%d,"uptime_secs":8,"busy":false,"browser":"manual"}`+"\n", id, os.Getpid())
			line, _ := bufio.NewReader(conn).ReadString('\n')
			if line != "" {
				fmt.Fprintln(conn, "busy")
			}
			conn.Close()
			received <- line
		}
	}()
	seen, err := h.EvalStatus(ctx)
	if err != nil || seen.Action() != "stop" || seen.PID != os.Getpid() || <-received != "" {
		t.Fatal(seen, err)
	}
	if b, err := json.Marshal(seen); err != nil || strings.Contains(string(b), id) {
		t.Fatal("instance exposed in status")
	}
	old := seen
	old.instance = strings.Repeat("b", 32)
	if _, err := h.StopEval(ctx, old); !errors.Is(err, errEvalChanged) || <-received != "" {
		t.Fatal("stop sent to replacement", err)
	}
	if s, err := h.StopEval(ctx, seen); !errors.Is(err, errEvalBusy) || !s.Busy || <-received != "stop "+id+"\n" {
		t.Fatal("server refusal lost", s, err)
	}
	if err := syscall.Flock(int(file.Fd()), syscall.LOCK_UN); err != nil {
		t.Fatal(err)
	}
	if s, err := h.EvalStatus(ctx); err != nil || s.Status != "stopped" {
		t.Fatal("stale endpoint treated as live", s, err)
	}
}
