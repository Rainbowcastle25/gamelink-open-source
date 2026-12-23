package main

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"net"
	"os"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/gamelink-project/gamelink/shim/gamehost"
	"github.com/gamelink-project/gamelink/shim/transport"
	"tailscale.com/tailcfg"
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

func TestLogLinesSurviveUntilTheyAreRead(t *testing.T) {
	request(t, "init", nil)
	defer request(t, "shutdown", nil)
	id := resourceID{"server", 1}
	mailbox.Lock()
	mailbox.events[id] = map[string]any{}
	mailbox.Unlock()
	read := func() (out logBuffer) {
		t.Helper()
		events, err := request(t, "events", nil)
		if err != nil {
			t.Fatal(err)
		}
		for _, event := range events.([]map[string]any) {
			out = event["value"].(logBuffer)
		}
		return out
	}
	logf := verboseLog(id, "SYNTHETIC_SECRET")
	logf("not recorded while the setting is off")
	if got := read(); len(got.Lines) != 0 {
		t.Fatal("logged without being asked to")
	}
	request(t, "verbose", map[string]any{"verbose": true})
	for i := range 50 {
		logf("line %d SYNTHETIC_SECRET\n", i)
	}
	got := read()
	if len(got.Lines) != 50 || got.Dropped != 0 {
		t.Fatalf("kept %d lines, dropped %d", len(got.Lines), got.Dropped)
	}
	for i, line := range got.Lines {
		if !strings.HasSuffix(line, fmt.Sprintf("[server] line %d [redacted]", i)) {
			t.Fatalf("line %d is %q", i, line)
		}
	}
	for range maxLogLines + 7 {
		logf("busy")
	}
	if got = read(); len(got.Lines) != maxLogLines || got.Dropped != 7 {
		t.Fatalf("kept %d lines, dropped %d", len(got.Lines), got.Dropped)
	}
	if got = read(); len(got.Lines) != 0 || got.Dropped != 0 {
		t.Fatal("lines were delivered twice")
	}

	// Everything together must fit one response, even when JSON escapes it all.
	mailbox.Lock()
	for i := range 32 {
		mailbox.events[resourceID{"noisy", uint64(i)}] = map[string]any{}
	}
	mailbox.Unlock()
	for i := range 32 {
		for range maxLogLines {
			logLine(resourceID{"noisy", uint64(i)}, "x"+strings.Repeat("\x01", 3*maxLogLine))
		}
	}
	event(id, "join_end", map[string]any{"failed": false})
	if out := response([]byte(`{"method":"events"}`)); !strings.Contains(string(out), "join_end") {
		t.Fatalf("log lines displaced a result: %.80s", out)
	}
}

func TestCheckOutcomes(t *testing.T) {
	for want, err := range map[string]error{
		"online":        nil,
		"cancelled":     context.Canceled,
		"error":         fmt.Errorf("asked: %w", transport.ErrNoResponse),
		"network_error": errRelayLookupTimeout,
		"failed":        errors.New("relay host is private or invalid"),
	} {
		if got := checkOutcome(err); got != want {
			t.Errorf("%v is %q, want %q", err, got, want)
		}
	}
	if got := checkOutcome(errors.New("could not resolve relay host")); got != "network_error" {
		t.Errorf("an unknown relay is %q", got)
	}
}

// Wi-Fi can be up while nothing answers name lookups. That is no reason to say
// that the server is offline.
func TestSilentNameLookupIsANetworkError(t *testing.T) {
	resolver, limit := net.DefaultResolver, relayLookupTimeout
	defer func() { net.DefaultResolver, relayLookupTimeout = resolver, limit }()
	relayLookupTimeout = 200 * time.Millisecond
	asked := make(chan struct{}, 100)
	net.DefaultResolver = &net.Resolver{PreferGo: true, Dial: func(ctx context.Context, _, _ string) (net.Conn, error) {
		asked <- struct{}{}
		<-ctx.Done()
		return nil, ctx.Err()
	}}
	request(t, "init", nil)
	defer request(t, "shutdown", nil)
	start := unknownRelay(t)
	started := time.Now()
	if got := start("check"); got["outcome"] != "network_error" {
		t.Errorf("a lookup without an answer is %v", got["outcome"])
	}
	if took := time.Since(started); len(asked) == 0 || took < relayLookupTimeout || took > 5*time.Second {
		t.Errorf("the lookup was asked %d times and took %v", len(asked), took)
	}
}

// The transport package has no error value for a failed lookup, so this guards
// the text that relayNotFound relies on.
func TestUnknownRelayNameIsANetworkError(t *testing.T) {
	request(t, "init", nil)
	defer request(t, "shutdown", nil)
	start := unknownRelay(t)
	if got := start("check"); got["outcome"] != "network_error" {
		t.Errorf("check reported %v", got)
	}
	if got := start("join"); got["networkError"] != true {
		t.Errorf("join reported %v", got)
	}
}

// unknownRelay returns a function that runs one check or join of a server whose
// relay does not exist, and returns its result.
func unknownRelay(t *testing.T) func(method string) map[string]any {
	t.Helper()
	generated := gamehost.Generate()
	keys := gamehost.Keys{PrivateKey: generated["privateKey"], PresharedKey: generated["presharedKey"], Region: &tailcfg.DERPRegion{
		RegionID: 1, RegionCode: "none", RegionName: "None", Nodes: []*tailcfg.DERPNode{{Name: "1a", RegionID: 1, HostName: "relay.invalid"}},
	}}
	addr, err := keys.Address(true)
	if err != nil {
		t.Fatal(err)
	}
	device, _ := request(t, "generate", nil)
	request(t, "identity", map[string]any{"privateKey": device.(map[string]any)["privateKey"]})
	return func(method string) map[string]any {
		t.Helper()
		options := map[string]any{"Game": "custom", "Proto": "tcp", "TunnelPort": 7000}
		if _, err := request(t, method, map[string]any{"id": method, "generation": 1, "address": addr, "options": options}); err != nil {
			t.Fatal(err)
		}
		for deadline := time.Now().Add(30 * time.Second); time.Now().Before(deadline); time.Sleep(20 * time.Millisecond) {
			events, _ := request(t, "events", nil)
			for _, event := range events.([]map[string]any) {
				if event["kind"] == method+"_end" {
					return event["value"].(map[string]any)
				}
			}
		}
		t.Fatalf("%s did not end", method)
		return nil
	}
}
