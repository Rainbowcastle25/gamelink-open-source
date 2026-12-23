package transport

import (
	"net/netip"
	"testing"
	"time"

	"github.com/tailscale/tailcat"
	"golang.org/x/time/rate"
	"tailscale.com/tailcfg"
	"tailscale.com/types/key"
)

func TestJoinRequestBatchesDeduplicateRateLimitAndCap(t *testing.T) {
	var g GameServer
	g.requests = joinRequests{
		newKeys: rate.NewLimiter(4, 8),
		pending: make(map[key.NodePublic]JoinRequest),
	}
	now := time.Now().UTC()
	peer := key.NewNode().Public()
	g.requests.record(peer, now)
	for i := 0; i < 20; i++ {
		g.requests.record(key.NewNode().Public(), now)
	}
	g.requests.record(peer, now.Add(time.Millisecond))
	batch := g.TakeRequests()
	if len(batch) != 8 {
		t.Fatalf("burst accepted %d keys, want 8", len(batch))
	}
	var repeated JoinRequest
	for _, entry := range batch {
		if entry.PublicKey == peer {
			repeated = entry
			break
		}
	}
	if repeated.Attempts != 2 || !repeated.FirstSeen.Equal(now) || !repeated.LastSeen.Equal(now.Add(time.Millisecond)) {
		t.Fatal("repeat knock lost its count or timestamps")
	}
	if len(g.TakeRequests()) != 0 {
		t.Fatal("a published batch was returned twice")
	}
	for i := 0; i < 40; i++ {
		g.requests.record(key.NewNode().Public(), now.Add(time.Duration(i+1)*time.Second))
	}
	if len(g.TakeRequests()) != maxPendingRequests {
		t.Fatal("batch did not cap its pending keys")
	}
}

func TestAllowClientAdmitsOnlyApprovedKeysAndRecordsRefusals(t *testing.T) {
	approved, stranger := key.NewNode().Public(), key.NewNode().Public()
	g := &GameServer{
		allowed: map[netip.Addr]key.NodePublic{PeerAddr(approved): approved},
		logf:    func(kind, message string) {}, stopping: make(chan struct{}),
	}
	g.requests.newKeys = rate.NewLimiter(4, 8)
	g.requests.pending = make(map[key.NodePublic]JoinRequest)
	if !g.allowClient(approved) || g.allowClient(stranger) || g.allowClient(key.NodePublic{}) {
		t.Fatal("wrong admission decision")
	}
	batch := g.TakeRequests()
	if len(batch) != 1 || batch[0].PublicKey != stranger || g.Stats().Denied != 1 {
		t.Fatalf("refusals recorded: %d, denied: %d", len(batch), g.Stats().Denied)
	}
	// A different key at an approved device's address is still a stranger.
	g.allowed[PeerAddr(stranger)] = approved
	if g.allowClient(stranger) {
		t.Fatal("admitted a key by its address alone")
	}
	g.TakeRequests()
	g.opts.ExpiresAt = time.Now().Add(-time.Second)
	if g.allowClient(approved) || g.allowClient(stranger) || len(g.TakeRequests()) != 0 {
		t.Fatal("an expired game admitted a device or collected a request")
	}
	g.opts.ExpiresAt = time.Time{}
	close(g.stopping)
	if g.allowClient(approved) {
		t.Fatal("a stopping game admitted a device")
	}
}

// Tailcat treats a missing hook as "allow everyone".
func TestTailcatServerNeverStartsWithoutAccessCheck(t *testing.T) {
	s := &tailcat.Server{Region: &tailcfg.DERPRegion{RegionID: 1, Nodes: []*tailcfg.DERPNode{{Name: "1a", RegionID: 1, HostName: "127.0.0.1"}}}}
	if err := startTailcat(s); err == nil {
		s.Close()
		t.Fatal("started a server that admits everyone")
	}
}

func TestCloseWithinBoundsAStuckClose(t *testing.T) {
	release := make(chan struct{})
	defer close(release)
	if closeWithin(20*time.Millisecond, closeFunc(func() error { <-release; return nil })) {
		t.Fatal("reported a stuck close as finished")
	}
	if !closeWithin(5*time.Second, closeFunc(func() error { return nil })) {
		t.Fatal("reported a finished close as stuck")
	}
}

type closeFunc func() error

func (f closeFunc) Close() error { return f() }
