package integration

import (
	"context"
	"io"
	"net"
	"net/netip"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"github.com/tailscale/tailcat"
	"tailscale.com/tailcfg"
	"tailscale.com/types/key"

	"github.com/gamelink-project/gamelink/shim/games"
	"github.com/gamelink-project/gamelink/shim/transport"
)

// startGame runs an in-process GameServer with the options the agent uses.
func startGame(t *testing.T, relay *tailcfg.DERPRegion, game games.Type, proto games.Protocol, port uint16, dest netip.AddrPort, approved ...key.NodePublic) (*transport.GameServer, *transport.PeerActivity) {
	t.Helper()
	keys := tailcat.NewPrivateKey()
	peers := transport.NewPeerActivity()
	host, err := transport.StartGameServer(transport.ServerOptions{
		Game: game, Protocol: proto, TunnelPort: port, Dest: dest,
		Private: keys.Private, PSK: keys.Public.PresharedKey, Region: relay,
		Approved: approved, CollectRequests: true, Peers: peers,
	})
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(host.Close)
	return host, peers
}

func deadDest(t *testing.T) netip.AddrPort {
	t.Helper()
	ln, err := net.Listen("tcp4", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	defer ln.Close()
	return ln.Addr().(*net.TCPAddr).AddrPort()
}

// One approved friend who opens many short connections must not be able to
// wedge the host. While the game is down the host closes each of them first,
// which leaves more endpoints in TIME-WAIT than netstack's outbound queue
// holds. Closing the server used to block forever there (tailcat#151), and
// with it every later revocation in any game.
func TestCloseReturnsAfterManyRecentConnections(t *testing.T) {
	identity := key.NewNode()
	host, _ := startGame(t, startRelay(t), games.Custom, games.TCP, 7000, deadDest(t), identity.Public())
	client := &tailcat.Client{Server: host.Addr(), Key: identity, Logf: quietLogf(t)}
	t.Cleanup(func() { client.Close() })

	const want = 600
	ctx, cancel := context.WithTimeout(context.Background(), 60*time.Second)
	defer cancel()
	var completed atomic.Int64
	var wg sync.WaitGroup
	for range 32 {
		wg.Go(func() {
			for completed.Load() < want && ctx.Err() == nil {
				dctx, dcancel := context.WithTimeout(ctx, 2*time.Second)
				c, err := client.DialTCPPort(dctx, 7000)
				dcancel()
				if err != nil {
					continue
				}
				_, err = io.Copy(io.Discard, c) // the host closes first
				c.Close()
				if err == nil {
					completed.Add(1)
				}
			}
		})
	}
	started := time.Now()
	wg.Wait()
	if completed.Load() < want {
		t.Fatalf("only %d connections completed", completed.Load())
	}
	t.Logf("%d connections in %v", completed.Load(), time.Since(started))

	closed := make(chan struct{})
	started = time.Now()
	go func() { host.Close(); close(closed) }()
	select {
	case <-closed:
		t.Logf("closed in %v", time.Since(started))
	case <-time.After(10 * time.Second):
		t.Fatal("closing the game server hung")
	}
}
