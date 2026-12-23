package main

import (
	"encoding/json"
	"os"
	"strings"
	"sync"
	"testing"
	"time"
)

func TestOwnedNetworkBoundary(t *testing.T) {
	invoke := func(method string) (any, error) { return dispatch([]byte(`{"method":"` + method + `"}`)) }
	invoke("shutdown")
	if _, err := invoke("generate"); err == nil {
		t.Fatal("uninitialized operation")
	}
	t.Setenv("TS_NETSTACK_KEEPALIVE_IDLE", "")
	if _, err := invoke("init"); err != nil {
		t.Fatal(err)
	}
	defer invoke("shutdown")
	if os.Getenv("TS_NETSTACK_KEEPALIVE_IDLE") == "" {
		t.Error("a hosted game would keep players whose device disappeared")
	}
	if _, err := invoke("init"); err == nil {
		t.Fatal("double init")
	}
	var wg sync.WaitGroup
	for range 20 {
		wg.Go(func() {
			for range 10 {
				if _, err := invoke("stats"); err != nil {
					t.Error(err)
				}
			}
		})
	}
	wg.Wait()
	for _, raw := range []string{`{`, strings.Repeat("x", maxInput+1), `{"method":"settings"}`} {
		var out map[string]json.RawMessage
		if json.Unmarshal(response([]byte(raw)), &out) != nil || out["error"] == nil {
			t.Fatal("invalid request accepted")
		}
	}
	if _, err := dispatch([]byte(`{"method":"stop","id":"absent","generation":1}`)); err != nil {
		t.Fatal(err)
	}
	invoke("shutdown")
	invoke("shutdown")
}
func TestMailboxRetainsCompletionAndLatestStatus(t *testing.T) {
	dispatch([]byte(`{"method":"init"}`))
	defer dispatch([]byte(`{"method":"shutdown"}`))
	id := resourceID{"server", 7}
	mailbox.Lock()
	mailbox.events[id] = map[string]any{}
	mailbox.Unlock()
	var wg sync.WaitGroup
	for n := range 100 {
		wg.Go(func() { event(id, "status", n) })
	}
	event(id, "join_end", map[string]any{"failed": false})
	wg.Wait()
	out, err := dispatch([]byte(`{"method":"events"}`))
	if err != nil || len(out.([]map[string]any)) != 2 {
		t.Fatal("completion lost")
	}
	dispatch([]byte(`{"method":"stop","id":"server","generation":6}`))
	mailbox.Lock()
	_, live := mailbox.events[id]
	mailbox.Unlock()
	if !live {
		t.Fatal("stale stop released newer generation")
	}
}

func request(t *testing.T, method string, fields map[string]any) (any, error) {
	t.Helper()
	r := map[string]any{"method": method}
	for k, v := range fields {
		r[k] = v
	}
	raw, err := json.Marshal(r)
	if err != nil {
		t.Fatal(err)
	}
	return dispatch(raw)
}

// quickStats checks that an unrelated command does not wait for a stop.
func quickStats(t *testing.T) {
	t.Helper()
	started := time.Now()
	if _, err := request(t, "stats", nil); err != nil {
		t.Fatal(err)
	}
	// Ending a busy game takes two seconds, so waiting for one is clearly longer.
	if took := time.Since(started); took > time.Second {
		t.Fatalf("stats waited %v for a stop", took)
	}
}

// A disconnect can take seconds when the host is gone. Everything else must go
// on, but the same server must not start again until it has finished.
func TestStopDoesNotHoldUpOtherCommands(t *testing.T) {
	request(t, "init", nil)
	defer request(t, "shutdown", nil)
	id := resourceID{"server", 1}
	joined := make(chan struct{}) // closed when the pending join has ended
	owner.Lock()
	owner.resources[id] = &resource{cancel: func() {}, done: joined}
	owner.Unlock()
	mailbox.Lock()
	mailbox.events[id] = map[string]any{"status": 1}
	mailbox.Unlock()

	stop := map[string]any{"id": "server", "generation": 1}
	stopped := make(chan error, 3)
	for range 2 { // a repeated stop waits for the first one
		go func() { _, err := request(t, "stop", stop); stopped <- err }()
	}
	waitClosing(t, func() bool { return owner.resources[id].closed != nil })
	quickStats(t)
	if _, err := request(t, "check", map[string]any{"id": "server", "generation": 2}); err == nil {
		t.Fatal("a replacement started while the old connection was closing")
	}
	event(id, "status", 2)
	if out, err := request(t, "events", nil); err != nil || len(out.([]map[string]any)) != 0 {
		t.Fatalf("a stopping connection still reported events: %v, %v", out, err)
	}
	go func() { _, err := request(t, "shutdown", nil); stopped <- err }()
	select {
	case <-stopped:
		t.Fatal("returned before the connection had closed")
	case <-time.After(100 * time.Millisecond):
	}
	close(joined)
	for range 3 {
		select {
		case err := <-stopped:
			if err != nil {
				t.Fatal(err)
			}
		case <-time.After(5 * time.Second):
			t.Fatal("a stop never finished")
		}
	}
}

func waitClosing(t *testing.T, closing func() bool) {
	t.Helper()
	for deadline := time.Now().Add(5 * time.Second); time.Now().Before(deadline); time.Sleep(time.Millisecond) {
		owner.Lock()
		ok := closing()
		owner.Unlock()
		if ok {
			return
		}
	}
	t.Fatal("the stop never began")
}
