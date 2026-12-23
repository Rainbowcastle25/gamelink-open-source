// The desktop archive owns only Tailcat resources. Rust owns the application,
// persistent storage, reducer state and iteration of generation-tagged effects.
package main

/*
#include <stdint.h>
#include <stdlib.h>
typedef struct { uint8_t *ptr; size_t len; } DesktopBuffer;
*/
import "C"
import (
	"context"
	"encoding/json"
	"errors"
	"sync"
	"time"
	"unsafe"

	"github.com/gamelink-project/gamelink/shim/gamehost"
	"github.com/gamelink-project/gamelink/shim/hosthttp"
	"github.com/gamelink-project/gamelink/shim/invite"
	"github.com/gamelink-project/gamelink/shim/transport"
	"github.com/tailscale/tailcat"
	"tailscale.com/types/key"
)

const maxInput = 32 * 1024
const maxOutput = 4 * 1024 * 1024

var errNotInitialized = errors.New("desktop is not initialized")

type resourceID struct {
	ID         string
	Generation uint64
}
type resource struct {
	cancel context.CancelFunc
	done   chan struct{}
	tun    *transport.Tunnel
	stopping
}

// close joins the producer, then ends its tunnel.
func (r *resource) close() {
	r.cancel()
	<-r.done
	if r.tun != nil {
		r.tun.Stop()
	}
}

// stopping lets a resource close without holding the owner lock. Its map entry
// stays until then, so nothing can replace it early.
type stopping struct {
	closed chan struct{} // nil until a stop begins; guarded by the owner lock
}

// begin marks the resource as closing. It returns the function that finishes
// the stop: the first caller closes the resource, later ones wait for that.
func (s *stopping) begin(shut func()) (finish func()) {
	if closed := s.closed; closed != nil {
		return func() { <-closed }
	}
	closed := make(chan struct{})
	s.closed = closed
	return func() { defer close(closed); shut() }
}

var owner struct {
	sync.Mutex
	initialized bool
	private     key.NodePrivate
	resources   map[resourceID]*resource
	hosts       map[resourceID]*hostedResource
	lan         *lanDiscovery
}
var mailbox struct {
	sync.Mutex
	events   map[resourceID]map[string]any
	logBytes int // held by all log buffers
}

// At most one latest status and one terminal result per owned generation, plus
// a bounded number of log lines (see log.go).
// Stopping a resource removes its slot, and later events from it are dropped.
func event(id resourceID, kind string, value any) {
	mailbox.Lock()
	defer mailbox.Unlock()
	if slot := mailbox.events[id]; slot != nil {
		slot[kind] = value
	}
}
func dispatch(input []byte) (any, error) {
	if len(input) > maxInput {
		return nil, errors.New("desktop request exceeds size limit")
	}
	var r struct {
		Method          string
		Verbose         bool
		ID              string
		Generation      uint64
		PrivateKey      string
		Address         string
		AllowLocalRelay bool
		Options         transport.TunnelOptions
		Game            hostedGame
		Keys            gamehost.Keys
		Approved        []string
		Sharing         bool
	}
	if json.Unmarshal(input, &r) != nil {
		return nil, errors.New("invalid desktop request")
	}
	if r.Method == "http" {
		return hosthttp.Do(input)
	}
	if r.Method == "host_resolve" {
		return resolveHostRelay() // network I/O must not block stop or revocation
	}
	// Closing can take seconds, and must not hold up other commands.
	if r.Method == "stop" {
		return nil, stopResource(resourceID{r.ID, r.Generation})
	}
	if r.Method == "host_revoke" {
		return nil, revokeHosted(resourceID{r.ID, r.Generation}, r.Approved)
	}
	if r.Method == "host_stop" {
		return stopHost(resourceID{r.ID, r.Generation})
	}
	if r.Method == "host_stop_all" {
		return stopAllHosts()
	}
	if r.Method == "verbose" {
		verbose.Store(r.Verbose)
		return nil, nil
	}
	owner.Lock()
	defer owner.Unlock()
	if r.Method == "init" {
		if owner.initialized {
			return nil, errors.New("desktop is already initialized")
		}
		owner.resources = map[resourceID]*resource{}
		owner.hosts = map[resourceID]*hostedResource{}
		owner.lan = newLANDiscovery()
		mailbox.events = map[resourceID]map[string]any{}
		mailbox.logBytes = 0
		verbose.Store(false)
		transport.EnableKeepalive()
		owner.initialized = true
		return nil, nil
	}
	if r.Method == "shutdown" {
		if owner.lan != nil {
			owner.lan.close()
			owner.lan = nil
		}
		// Everything closes at once, including what is already closing. No
		// command can start anything before all of it has finished.
		var closing sync.WaitGroup
		for _, host := range owner.hosts {
			closing.Go(host.begin(host.server.Close))
		}
		for _, res := range owner.resources {
			closing.Go(res.begin(res.close))
		}
		closing.Wait()
		clear(owner.hosts)
		clear(owner.resources)
		mailbox.Lock()
		mailbox.events = nil
		mailbox.Unlock()
		owner.private = key.NodePrivate{}
		owner.initialized = false
		return nil, nil
	}
	if !owner.initialized {
		return nil, errNotInitialized
	}
	switch r.Method {
	case "host_generate":
		return gamehost.Generate(), nil
	case "host_public_key":
		return r.Keys.PublicKey()
	case "host_address":
		return r.Keys.Address(false)
	case "host_start":
		return nil, startHost(resourceID{r.ID, r.Generation}, r.Game, r.Keys, r.Approved)
	case "host_allow":
		host, ok := owner.hosts[resourceID{r.ID, r.Generation}]
		if !ok || host.closed != nil {
			return nil, errors.New("host resource is unavailable")
		}
		approved, err := gamehost.ParseApproved(r.Approved)
		if err != nil {
			return nil, err
		}
		return nil, host.server.AddApproved(approved)
	case "host_peers":
		snapshots := make(map[string]hostSnapshot, len(owner.hosts))
		for id, host := range owner.hosts {
			if host.closed != nil {
				continue
			}
			snapshots[id.ID] = host.snapshot()
		}
		return snapshots, nil
	case "lan_scan":
		ttl := lanPacketTTL
		if r.Sharing {
			ttl = lanShareTTL
		}
		return owner.lan.poll(ttl)
	case "lan_packets":
		return owner.lan.snapshot(lanPacketTTL)
	case "lan_close":
		owner.lan.close()
		return nil, nil
	case "generate":
		private := key.NewNode()
		text, _ := private.MarshalText()
		return map[string]any{"privateKey": string(text), "publicKey": private.Public().String()}, nil
	case "identity":
		if owner.private.UnmarshalText([]byte(r.PrivateKey)) != nil || owner.private.IsZero() {
			return nil, errors.New("invalid device identity")
		}
		return owner.private.Public().String(), nil
	case "validate":
		details, err := invite.ValidateAddr(r.Address, invite.Options{AllowLocalRelay: r.AllowLocalRelay})
		if err != nil {
			return nil, err
		}
		return struct {
			invite.Details
			PublicKey string `json:"serverPublicKey"`
		}{details, details.ServerPublicKey}, nil
	case "events":
		mailbox.Lock()
		defer mailbox.Unlock()
		out := []map[string]any{}
		for id, slot := range mailbox.events {
			for kind, value := range slot {
				if lines, ok := value.(*logBuffer); ok {
					value = *lines
				}
				out = append(out, map[string]any{"id": id.ID, "generation": id.Generation, "kind": kind, "value": value})
				delete(slot, kind)
			}
		}
		mailbox.logBytes = 0
		return out, nil
	case "stats":
		out := map[string]liveStatus{}
		for id, res := range owner.resources {
			if res.closed != nil {
				continue
			}
			select {
			case <-res.done:
				if res.tun != nil {
					out[id.ID] = liveStatus{res.tun.Status(), id.Generation}
				}
			default:
			}
		}
		return out, nil
	case "join", "check":
		id := resourceID{r.ID, r.Generation}
		if r.ID == "" || r.Generation == 0 {
			return nil, errors.New("invalid resource generation")
		}
		for live := range owner.resources {
			if live.ID == r.ID {
				return nil, errors.New("resource must be stopped before replacement")
			}
		}
		ctx, cancel := context.WithCancel(context.Background())
		res := &resource{cancel: cancel, done: make(chan struct{})}
		owner.resources[id] = res
		mailbox.Lock()
		mailbox.events[id] = map[string]any{}
		mailbox.Unlock()
		private := owner.private
		opts := r.Options
		opts.Identity = private
		opts.Addr = tailcat.Addr(r.Address)
		opts.AllowLocalRelay = r.AllowLocalRelay
		raw, _ := private.MarshalText()
		secrets := []string{string(raw), r.Address}
		if ci, err := tailcat.ParseAddr(opts.Addr); err == nil {
			psk, _ := ci.PresharedKey.MarshalText()
			secrets = append(secrets, string(psk))
		}
		opts.Logf = verboseLog(id, secrets...)
		if r.Method == "join" {
			opts.OnStatus = func(s transport.Status) { event(id, "status", s) }
			go func() {
				defer close(res.done)
				tun, err := transport.Join(ctx, opts)
				res.tun = tun
				result := map[string]any{"hasTunnel": tun != nil, "failed": err != nil, "cancelled": errors.Is(err, context.Canceled), "noResponse": errors.Is(err, transport.ErrNoResponse)}
				if err != nil {
					result["error"] = err.Error()
					// Join gives up on the lookup itself only when it takes too long.
					result["networkError"] = relayNotFound(err) || err == context.DeadlineExceeded
				}
				if tun != nil {
					result["status"] = tun.Status()
				}
				event(id, "join_end", result)
			}()
		} else {
			go func() {
				defer close(res.done)
				timeout, stop := context.WithTimeout(ctx, 20*time.Second)
				defer stop()
				var latency time.Duration
				var path transport.Path
				var reachable string
				err := lookUpRelay(timeout, opts)
				if err == nil {
					latency, path, reachable, err = transport.CheckEndpoint(timeout, opts)
				}
				result := map[string]any{"outcome": checkOutcome(err), "latencyMs": float64(latency) / float64(time.Millisecond), "path": string(path), "gameReachable": reachable}
				if result["outcome"] == "failed" {
					result["error"] = err.Error()
				}
				event(id, "check_end", result)
			}()
		}
		return nil, nil
	default:
		return nil, errors.New("unknown desktop operation")
	}
}

// liveStatus says which connection a status belongs to. One that is closing
// still has a status, and must not pass for its successor's.
type liveStatus struct {
	transport.Status
	Generation uint64 `json:"generation"`
}

// relayLookupTimeout leaves a check enough time to ask the server afterwards.
var relayLookupTimeout = 10 * time.Second

var errRelayLookupTimeout = errors.New("looking up the relay host took too long")

// lookUpRelay finds out whether this PC can look up the relay's name, before a
// check asks the server. The check's own lookup shares its time limit with the
// question to the server, so its timeout does not say which of them was silent.
func lookUpRelay(ctx context.Context, opts transport.TunnelOptions) error {
	limited, cancel := context.WithTimeout(ctx, relayLookupTimeout)
	defer cancel()
	_, err := transport.PinRelayAddress(limited, opts.Addr, opts.AllowLocalRelay)
	if errors.Is(err, context.DeadlineExceeded) {
		return errRelayLookupTimeout
	}
	return err
}

// relayNotFound reports whether the relay's name could not be looked up. That
// happens before anything is sent, so it says nothing about the server. Usually
// this PC has no internet connection.
func relayNotFound(err error) bool {
	return err != nil && (errors.Is(err, errRelayLookupTimeout) || err.Error() == "could not resolve relay host")
}

// checkOutcome keeps "the server did not answer" apart from failures that never
// got as far as asking it. lookUpRelay reports its own timeout, so a plain one
// means that the relay was found and the server stayed silent.
func checkOutcome(err error) string {
	switch {
	case err == nil:
		return "online"
	case errors.Is(err, context.Canceled):
		return "cancelled"
	case errors.Is(err, transport.ErrNoResponse), errors.Is(err, context.DeadlineExceeded):
		return "error"
	case relayNotFound(err):
		return "network_error"
	default:
		return "failed"
	}
}

// stopResource returns once the join or check has fully closed.
func stopResource(id resourceID) error {
	owner.Lock()
	if !owner.initialized {
		owner.Unlock()
		return errNotInitialized
	}
	res, finish := owner.resources[id], func() {}
	if res != nil {
		finish = res.begin(res.close)
	}
	mailbox.Lock()
	delete(mailbox.events, id)
	mailbox.Unlock()
	owner.Unlock()

	finish()
	owner.Lock()
	defer owner.Unlock()
	if res != nil && owner.resources[id] == res {
		delete(owner.resources, id)
	}
	return nil
}
func response(input []byte) (out []byte) {
	defer func() {
		if recover() != nil {
			out = []byte(`{"error":"desktop command failed"}`)
		}
	}()
	v, err := dispatch(input)
	if err != nil {
		out, _ = json.Marshal(map[string]any{"error": err.Error()})
	} else {
		out, err = json.Marshal(map[string]any{"ok": v})
		if err != nil {
			return []byte(`{"error":"desktop response failed"}`)
		}
	}
	if len(out) > maxOutput {
		return []byte(`{"error":"desktop response exceeds size limit"}`)
	}
	return out
}

//export gamelink_desktop_call
func gamelink_desktop_call(ptr *C.uint8_t, length C.size_t) C.DesktopBuffer {
	var out []byte
	if length > maxInput || (length > 0 && ptr == nil) {
		out = []byte(`{"error":"invalid desktop request size"}`)
	} else {
		out = response(C.GoBytes(unsafe.Pointer(ptr), C.int(length)))
	}
	return C.DesktopBuffer{ptr: (*C.uint8_t)(C.CBytes(out)), len: C.size_t(len(out))}
}

//export gamelink_desktop_free
func gamelink_desktop_free(buf C.DesktopBuffer) {
	// Buffers belong to C malloc, never Go. Exactly one free by the Rust caller.
	if buf.ptr != nil {
		clear(unsafe.Slice((*byte)(unsafe.Pointer(buf.ptr)), int(buf.len)))
		C.free(unsafe.Pointer(buf.ptr))
	}
}
func main() {}
