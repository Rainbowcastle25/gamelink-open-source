package transport

import (
	"context"
	"testing"

	"github.com/tailscale/tailcat"
)

// Stop can run at the moment a reconnect finishes. The new client must then be
// closed by the reconnect, because Stop has already taken the old one.
func TestStoppedTunnelRefusesANewClient(t *testing.T) {
	ctx, cancel := context.WithCancel(context.Background())
	tun := &Tunnel{ctx: ctx, cancel: cancel, conns: newConnSet()}
	first := &tailcat.Client{}
	if !tun.adopt(first) || tun.client() != first {
		t.Fatal("a running tunnel did not adopt its client")
	}
	tun.releaseClient() // this client never connected, so Stop must not drain it
	tun.Stop()
	if tun.adopt(&tailcat.Client{}) || tun.client() != nil {
		t.Fatal("a stopped tunnel adopted a client that nothing would close")
	}
}
