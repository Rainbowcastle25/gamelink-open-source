package integration

import (
	"context"
	"errors"
	"io"
	"net"
	"net/netip"
	"os"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"github.com/tailscale/tailcat"
	"tailscale.com/envknob"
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

// eofGame accepts connections and reports when each one ends.
func eofGame(t *testing.T) (netip.AddrPort, <-chan struct{}) {
	t.Helper()
	ln, err := net.Listen("tcp4", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { ln.Close() })
	ended := make(chan struct{}, 16)
	go func() {
		for {
			c, err := ln.Accept()
			if err != nil {
				return
			}
			go func() {
				n, _ := io.Copy(c, c)
				c.Close()
				if n > 0 { // ignore health checks
					ended <- struct{}{}
				}
			}()
		}
	}()
	return ln.Addr().(*net.TCPAddr).AddrPort(), ended
}

// Disconnecting must end the player's session on the host, not just locally.
func TestDisconnectEndsTheSessionOnTheHost(t *testing.T) {
	dest, ended := eofGame(t)
	identity := key.NewNode()
	host, _ := startGame(t, startRelay(t), games.Custom, games.TCP, 7000, dest, identity.Public())
	for i := range 5 {
		tun, err := transport.Join(context.Background(), desktopOpts(host.Addr(), games.TCP, 7000, identity, true))
		if err != nil {
			t.Fatal(err)
		}
		c, err := net.Dial("tcp", tun.Status().LocalAddr)
		if err != nil {
			t.Fatal(err)
		}
		defer c.Close()
		if err := echoOnce(c, "playing", 5*time.Second); err != nil {
			t.Fatal(err)
		}
		tun.Stop()
		select {
		case <-ended:
		case <-time.After(3 * time.Second):
			t.Fatalf("round %d: the game still had the player 3s after disconnecting", i+1)
		}
	}
	waitIdle(t, host, 3*time.Second)
}

// A check opens a connection too, and must not leave it behind on the host.
func TestCheckLeavesNoSessionOnTheHost(t *testing.T) {
	identity := key.NewNode()
	host, _ := startGame(t, startRelay(t), games.Custom, games.TCP, 7000, tcpEcho(t), identity.Public())
	ctx, cancel := context.WithTimeout(context.Background(), 20*time.Second)
	defer cancel()
	if _, _, _, err := transport.CheckEndpoint(ctx, desktopOpts(host.Addr(), games.TCP, 7000, identity, true)); err != nil {
		t.Fatal(err)
	}
	if host.Stats().Accepted == 0 {
		t.Fatal("the check never reached the game port")
	}
	waitIdle(t, host, 3*time.Second)
}

// A laptop that sleeps or crashes cannot say goodbye.
func TestVanishedPlayerIsNoticed(t *testing.T) {
	t.Setenv("TS_NETSTACK_KEEPALIVE_IDLE", "")
	t.Setenv("TS_NETSTACK_KEEPALIVE_INTERVAL", "")
	transport.EnableKeepalive()
	if idle, interval := os.Getenv("TS_NETSTACK_KEEPALIVE_IDLE"), os.Getenv("TS_NETSTACK_KEEPALIVE_INTERVAL"); idle != "30s" || interval != "10s" {
		t.Fatalf("keepalive = %q, %q", idle, interval)
	}
	// Shorter timers, so the test does not take two minutes.
	envknob.Setenv("TS_NETSTACK_KEEPALIVE_IDLE", "1s")
	envknob.Setenv("TS_NETSTACK_KEEPALIVE_INTERVAL", "500ms")
	t.Cleanup(func() {
		envknob.Setenv("TS_NETSTACK_KEEPALIVE_IDLE", "")
		envknob.Setenv("TS_NETSTACK_KEEPALIVE_INTERVAL", "")
	})
	relayOnly(t)
	dest, ended := eofGame(t)
	identity := key.NewNode()
	host, _ := startGame(t, startRelay(t), games.Custom, games.TCP, 7000, dest, identity.Public())
	addr, link := throughLink(t, host.Addr())
	tun, err := transport.Join(context.Background(), desktopOpts(addr, games.TCP, 7000, identity, true))
	if err != nil {
		t.Fatal(err)
	}
	defer tun.Stop()
	c, err := net.Dial("tcp", tun.Status().LocalAddr)
	if err != nil {
		t.Fatal(err)
	}
	defer c.Close()
	if err := echoOnce(c, "playing", 5*time.Second); err != nil {
		t.Fatal(err)
	}
	time.Sleep(500 * time.Millisecond) // let the last acknowledgment out
	link.interrupt(true)
	select {
	case <-ended:
	case <-time.After(20 * time.Second):
		t.Fatal("the game kept a player whose device disappeared")
	}
}

func waitIdle(t *testing.T, host *transport.GameServer, limit time.Duration) {
	t.Helper()
	for deadline := time.Now().Add(limit); time.Now().Before(deadline); time.Sleep(20 * time.Millisecond) {
		if host.Stats().Active == 0 {
			return
		}
	}
	t.Fatalf("the host still holds %d sessions", host.Stats().Active)
}

// Stopping the agent waits for every game, but not for one after the other.
func TestAgentShutdownWithBusyGames(t *testing.T) {
	env := newAgentEnv(t, startRelay(t))
	identity, pub := newKey()
	dest := tcpEcho(t)
	names := []string{"a", "b", "c", "d", "e"}
	for _, name := range names {
		env.addGame(name, games.Custom, games.TCP, 7000, dest)
		env.approve(name, pub, "player")
	}
	env.serve()
	var sessions []net.Conn
	for _, name := range names {
		tun, err := transport.Join(context.Background(), desktopOpts(env.addr(name), games.TCP, 7000, identity, true))
		if err != nil {
			t.Fatal(err)
		}
		defer tun.Stop()
		c, err := net.Dial("tcp", tun.Status().LocalAddr)
		if err != nil {
			t.Fatal(err)
		}
		defer c.Close()
		if err := echoOnce(c, "playing", 5*time.Second); err != nil {
			t.Fatal(err)
		}
		sessions = append(sessions, c)
	}
	started := time.Now()
	env.stop()
	if took := time.Since(started); took > 6*time.Second {
		t.Fatalf("stopping %d busy games took %v", len(names), took)
	}
	for _, c := range sessions {
		c.SetReadDeadline(time.Now().Add(2 * time.Second))
		var timeout net.Error
		if _, err := c.Read(make([]byte, 1)); err == nil || (errors.As(err, &timeout) && timeout.Timeout()) {
			t.Fatal("a session survived the agent")
		}
	}
}

// refusingHost is an echo host that can be told to refuse new connections.
func refusingHost(t *testing.T, identity key.NodePrivate) (tailcat.Addr, *atomic.Bool) {
	t.Helper()
	var refusing atomic.Bool
	host := &tailcat.Server{
		Key: key.NewNode(), Region: startRelay(t), Logf: quietLogf(t),
		AllowClient: func(k key.NodePublic) bool { return k == identity.Public() },
		OnTCP: func(uint16) func(net.Conn) {
			if refusing.Load() {
				return nil
			}
			return func(c net.Conn) { defer c.Close(); io.Copy(c, c) }
		},
	}
	if err := host.Start(); err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { host.Close() })
	return host.TailcatAddr(), &refusing
}

// A host can refuse a new connection for a moment, as 0.2.0 does while it
// stops. The refusal itself crossed the tunnel, so the tunnel works, and
// replacing it would end the sessions that are still open.
func TestRefusedConnectionsKeepTheOpenSession(t *testing.T) {
	identity := key.NewNode()
	addr, refusing := refusingHost(t, identity)
	tun, err := transport.Join(context.Background(), desktopOpts(addr, games.TCP, 7000, identity, true))
	if err != nil {
		t.Fatal(err)
	}
	defer tun.Stop()
	open, err := net.Dial("tcp", tun.Status().LocalAddr)
	if err != nil {
		t.Fatal(err)
	}
	defer open.Close()
	if err := echoOnce(open, "before", 5*time.Second); err != nil {
		t.Fatal(err)
	}
	refusing.Store(true)
	for range 4 {
		c, err := net.Dial("tcp", tun.Status().LocalAddr)
		if err != nil {
			t.Fatal(err)
		}
		ended(t, c, 5*time.Second, "a refused connection")
		c.Close()
	}
	time.Sleep(3 * time.Second) // time to notice, probe and replace the client
	if err := echoOnce(open, "after", 5*time.Second); err != nil {
		t.Fatalf("refused connections ended the open session: %v", err)
	}
	if st := tun.Status(); st.Reconnects != 0 || st.State != transport.StateConnected {
		t.Fatalf("state %s after %d reconnects", st.State, st.Reconnects)
	}
}
