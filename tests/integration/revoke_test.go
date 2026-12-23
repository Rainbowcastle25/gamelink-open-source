package integration

import (
	"context"
	"errors"
	"io"
	"net"
	"net/netip"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"github.com/tailscale/tailcat"
	"tailscale.com/types/key"

	"github.com/gamelink-project/gamelink/shim/games"
	"github.com/gamelink-project/gamelink/shim/transport"
)

// rawClient connects a device directly, without GameLink's client.
func rawClient(t *testing.T, host *transport.GameServer, identity key.NodePrivate) *tailcat.Client {
	t.Helper()
	cl := &tailcat.Client{Server: host.Addr(), Key: identity, Logf: quietLogf(t)}
	t.Cleanup(func() { cl.Close() })
	return cl
}

func dialPort(cl *tailcat.Client, port uint16, limit time.Duration) (net.Conn, error) {
	ctx, cancel := context.WithTimeout(context.Background(), limit)
	defer cancel()
	return cl.DialTCPPort(ctx, port)
}

// ended reports an error unless the other side closes c. A timeout means it is still open.
func ended(t *testing.T, c net.Conn, limit time.Duration, what string) {
	t.Helper()
	c.SetReadDeadline(time.Now().Add(limit))
	_, err := io.Copy(io.Discard, c)
	var timeout net.Error
	if errors.As(err, &timeout) && timeout.Timeout() {
		t.Errorf("%s is still open", what)
	}
}

// Revoking one friend ends that friend's access and nobody else's session.
func TestRevokeOneDeviceKeepsTheOthersPlaying(t *testing.T) {
	alice, bob := key.NewNode(), key.NewNode()
	host, _ := startGame(t, startRelay(t), games.Custom, games.TCP, 7000, tcpEcho(t), alice.Public(), bob.Public())
	bobClient := rawClient(t, host, bob)
	aliceConn, err := dialPort(rawClient(t, host, alice), 7000, 15*time.Second)
	if err != nil {
		t.Fatal(err)
	}
	bobConn, err := dialPort(bobClient, 7000, 15*time.Second)
	if err != nil {
		t.Fatal(err)
	}
	for _, c := range []net.Conn{aliceConn, bobConn} {
		if err := echoOnce(c, "before", 5*time.Second); err != nil {
			t.Fatal(err)
		}
	}
	started := time.Now()
	if err := host.Revoke([]key.NodePublic{bob.Public()}); err != nil {
		t.Fatal(err)
	}
	t.Logf("revoked in %v", time.Since(started))
	if n := host.Stats().Active; n != 1 {
		t.Fatalf("%d sessions left, want only alice's", n)
	}
	ended(t, bobConn, 3*time.Second, "the revoked device's session")
	if err := echoOnce(aliceConn, "after", 5*time.Second); err != nil {
		t.Fatalf("revoking bob ended alice's session: %v", err)
	}
	// Neither bob's live client nor a new one gets back in.
	if c, err := dialPort(bobClient, 7000, 2*time.Second); err == nil {
		c.SetDeadline(time.Now().Add(2 * time.Second))
		if err := echoOnce(c, "x", 2*time.Second); err == nil {
			t.Fatal("the revoked device's client still reaches the game")
		}
	}
	ctx, cancel := context.WithTimeout(context.Background(), 3*time.Second)
	defer cancel()
	if _, err := rawClient(t, host, bob).Ping(ctx); err == nil {
		t.Fatal("the host answered a revoked device")
	}
	// The attempt is a normal join request, and approving it works again.
	if requests := host.TakeRequests(); len(requests) != 1 || requests[0].PublicKey != bob.Public() {
		t.Fatalf("%d join requests, want bob's", len(requests))
	}
	if err := host.AddApproved([]key.NodePublic{bob.Public()}); err != nil {
		t.Fatal(err)
	}
	again, err := dialPort(rawClient(t, host, bob), 7000, 15*time.Second)
	if err != nil {
		t.Fatalf("approved again but could not connect: %v", err)
	}
	if err := echoOnce(again, "again", 5*time.Second); err != nil {
		t.Fatal(err)
	}
	if err := echoOnce(aliceConn, "still here", 5*time.Second); err != nil {
		t.Fatal(err)
	}
}

func TestRevokeRefusesWhatNeedsARestart(t *testing.T) {
	alice, bob := key.NewNode(), key.NewNode()
	host, _ := startGame(t, startRelay(t), games.Custom, games.TCP, 7000, tcpEcho(t), alice.Public(), bob.Public())
	for name, keys := range map[string][]key.NodePublic{
		"everyone": {alice.Public(), bob.Public()},
		"stranger": {key.NewNode().Public()},
		"no key":   {{}},
	} {
		if err := host.Revoke(keys); err == nil {
			t.Errorf("%s: revoked without a restart", name)
		}
	}
	if _, err := dialPort(rawClient(t, host, alice), 7000, 15*time.Second); err != nil {
		t.Fatalf("a refused revocation changed access: %v", err)
	}
	host.Close()
	if err := host.Revoke([]key.NodePublic{bob.Public()}); err == nil {
		t.Error("revoked on a stopped server")
	}
}

// countingGame records whether anything arrives, by the first byte sent.
type countingGame struct {
	addr netip.AddrPort
	from [256]atomic.Int64
}

func newCountingGame(t *testing.T) *countingGame {
	t.Helper()
	ln, err := net.Listen("tcp4", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { ln.Close() })
	g := &countingGame{addr: ln.Addr().(*net.TCPAddr).AddrPort()}
	go func() {
		for {
			c, err := ln.Accept()
			if err != nil {
				return
			}
			go func() {
				defer c.Close()
				buf := make([]byte, 1)
				for {
					if _, err := io.ReadFull(c, buf); err != nil {
						return
					}
					g.from[buf[0]].Add(1)
				}
			}()
		}
	}()
	return g
}

// The moment Revoke returns, nothing from that device may reach the game, even
// if it was connecting and sending at full speed through every step.
func TestRevokeHoldsUnderConstantConnecting(t *testing.T) {
	relay := startRelay(t)
	alice, bob := key.NewNode(), key.NewNode()
	game := newCountingGame(t)
	for round := range 8 {
		host, _ := startGame(t, relay, games.Custom, games.TCP, 7000, game.addr, alice.Public(), bob.Public())
		done := make(chan struct{})
		var wg sync.WaitGroup
		// The client is only now being admitted, so that races the revocation too.
		cl := rawClient(t, host, bob)
		for range 8 {
			wg.Go(func() {
				for {
					select {
					case <-done:
						return
					default:
					}
					c, err := dialPort(cl, 7000, time.Second)
					if err != nil {
						continue
					}
					c.SetDeadline(time.Now().Add(200 * time.Millisecond))
					for {
						if _, err := c.Write([]byte("b")); err != nil {
							break
						}
					}
					c.Close()
				}
			})
		}
		// Sweep the revocation across startup, admission and steady state.
		time.Sleep(time.Duration(round*round) * 12 * time.Millisecond)
		if err := host.Revoke([]key.NodePublic{bob.Public()}); err != nil {
			t.Fatalf("round %d: %v", round, err)
		}
		time.Sleep(50 * time.Millisecond) // bytes already on the loopback socket
		before := game.from['b'].Load()
		time.Sleep(1200 * time.Millisecond)
		if n := game.from['b'].Load() - before; n != 0 {
			t.Fatalf("round %d: %d bytes reached the game after the revocation", round, n)
		}
		if n := host.Stats().Active; n != 0 {
			t.Fatalf("round %d: %d sessions left", round, n)
		}
		close(done)
		wg.Wait()
		t.Logf("round %d: %d bytes before the revocation", round, before)
		host.Close()
	}
}

func TestRevokeEndsUDPFlowsAndKeepsOthers(t *testing.T) {
	alice, bob := key.NewNode(), key.NewNode()
	game, sources := udpSources(t)
	host, _ := startGame(t, startRelay(t), games.Custom, games.UDP, 7000, game, alice.Public(), bob.Public())
	join := func(identity key.NodePrivate) *udpPlayer {
		tun, err := transport.Join(context.Background(), desktopOpts(host.Addr(), games.UDP, 7000, identity, false))
		if err != nil {
			t.Fatal(err)
		}
		t.Cleanup(tun.Stop)
		p := newUDPPlayer(t, tun.Status().LocalAddr)
		p.waitReply(t, 10*time.Second)
		return p
	}
	alicePlayer, bobPlayer := join(alice), join(bob)
	if err := host.Revoke([]key.NodePublic{bob.Public()}); err != nil {
		t.Fatal(err)
	}
	time.Sleep(200 * time.Millisecond)
	last, seen := bobPlayer.received.Load(), sources()
	for range 4 {
		alicePlayer.waitReply(t, 2*time.Second)
		time.Sleep(500 * time.Millisecond)
	}
	if bobPlayer.received.Load() != last {
		t.Fatal("the revoked device still gets replies")
	}
	if sources() != seen {
		t.Fatal("a new flow reached the game after the revocation")
	}
}

// bridgeStub holds both of a phone's connections, as the console bridge does.
type bridgeStub struct{ tcp, udp atomic.Int64 }

func (b *bridgeStub) HandleTCP(c net.Conn) {
	b.tcp.Add(1)
	defer b.tcp.Add(-1)
	io.Copy(io.Discard, c)
}
func (b *bridgeStub) HandleUDP(c tailcat.ConnPacketConn) {
	b.udp.Add(1)
	defer b.udp.Add(-1)
	buf := make([]byte, 64)
	for {
		if _, err := c.Read(buf); err != nil {
			return
		}
	}
}
func (b *bridgeStub) Close() error { return nil }

func TestRevokeEndsBedrockAndConsoleSessions(t *testing.T) {
	relay := startRelay(t)
	phone, other := key.NewNode(), key.NewNode()

	t.Run("bedrock media", func(t *testing.T) {
		dest, _ := syntheticBedrock(t)
		host, _ := startGame(t, relay, games.MinecraftBedrock, games.UDP, 19132, dest, phone.Public(), other.Public())
		opts := desktopOpts(host.Addr(), games.UDP, 19132, phone, false)
		opts.Game = games.MinecraftBedrock
		tun, err := transport.Join(context.Background(), opts)
		if err != nil {
			t.Fatal(err)
		}
		defer tun.Stop()
		waitIdle(t, host, 3*time.Second)
		postOffer(t, tun.Status().LocalAddr)
		if host.Stats().Active != 1 {
			t.Fatalf("active = %d, want the media stream", host.Stats().Active)
		}
		if err := host.Revoke([]key.NodePublic{phone.Public()}); err != nil {
			t.Fatal(err)
		}
		if host.Stats().Active != 0 {
			t.Fatal("the media stream survived the revocation")
		}
	})

	t.Run("console bridge", func(t *testing.T) {
		bridge := &bridgeStub{}
		keys := tailcat.NewPrivateKey()
		host, err := transport.StartGameServer(transport.ServerOptions{
			Game: games.MinecraftBedrock, Protocol: games.UDP, TunnelPort: 19132, Dest: udpEcho(t),
			Private: keys.Private, PSK: keys.Public.PresharedKey, Region: relay,
			Approved: []key.NodePublic{phone.Public(), other.Public()}, ConsoleBridge: bridge,
		})
		if err != nil {
			t.Fatal(err)
		}
		defer host.Close()
		cl := rawClient(t, host, phone)
		control, err := dialPort(cl, 19132, 15*time.Second)
		if err != nil {
			t.Fatal(err)
		}
		media, err := cl.DialUDPPort(context.Background(), 19132)
		if err != nil {
			t.Fatal(err)
		}
		for deadline := time.Now().Add(10 * time.Second); bridge.tcp.Load() != 1 || bridge.udp.Load() != 1; time.Sleep(20 * time.Millisecond) {
			media.Write([]byte("media"))
			if time.Now().After(deadline) {
				t.Fatal("the phone never connected")
			}
		}
		if err := host.Revoke([]key.NodePublic{phone.Public()}); err != nil {
			t.Fatal(err)
		}
		if bridge.tcp.Load() != 0 || bridge.udp.Load() != 0 {
			t.Fatal("a console connection survived the revocation")
		}
		ended(t, control, 3*time.Second, "the phone's control connection")
	})
}

// The same through the shipped agent: the other player's connection carries on.
func TestAgentRevocationKeepsOtherSessions(t *testing.T) {
	env := newAgentEnv(t, startRelay(t))
	env.addGame("mc", games.Custom, games.TCP, 7000, tcpEcho(t))
	alice, alicePub := newKey()
	bob, bobPub := newKey()
	env.approve("mc", alicePub, "alice")
	env.approve("mc", bobPub, "bob")
	env.serve()
	addr := env.addr("mc")
	connect := func(identity key.NodePrivate) net.Conn {
		tun, err := transport.Join(context.Background(), desktopOpts(addr, games.TCP, 7000, identity, false))
		if err != nil {
			t.Fatal(err)
		}
		t.Cleanup(tun.Stop)
		c, err := net.Dial("tcp", tun.Status().LocalAddr)
		if err != nil {
			t.Fatal(err)
		}
		t.Cleanup(func() { c.Close() })
		if err := echoOnce(c, "before", 5*time.Second); err != nil {
			t.Fatal(err)
		}
		return c
	}
	aliceConn, bobConn := connect(alice), connect(bob)
	started := time.Now()
	env.revoke("mc", bobPub)
	ended(t, bobConn, 10*time.Second, "the revoked player's session")
	t.Logf("bob's session ended %v after the command", time.Since(started).Round(time.Millisecond))
	env.waitApproved("mc", 1)
	for range 5 {
		if err := echoOnce(aliceConn, "alice plays on", 5*time.Second); err != nil {
			t.Fatalf("revoking bob ended alice's session: %v", err)
		}
		time.Sleep(time.Second)
	}
	opts := desktopOpts(addr, games.TCP, 7000, bob, false)
	opts.ConnectTimeout = 4 * time.Second
	if tun, err := transport.Join(context.Background(), opts); err == nil {
		tun.Stop()
		t.Fatal("the revoked device joined again")
	}
}

// An invitation can expire, or the app can quit, in the middle of a revocation.
func TestRevokeWhileTheServerCloses(t *testing.T) {
	relay := startRelay(t)
	alice, bob := key.NewNode(), key.NewNode()
	dest := tcpEcho(t)
	var wg sync.WaitGroup
	for round := range 12 {
		host, _ := startGame(t, relay, games.Custom, games.TCP, 7000, dest, alice.Public(), bob.Public())
		c, err := dialPort(rawClient(t, host, bob), 7000, 15*time.Second)
		if err != nil {
			t.Fatal(err)
		}
		if err := echoOnce(c, "x", 5*time.Second); err != nil {
			t.Fatal(err)
		}
		wg.Go(func() { _ = host.Revoke([]key.NodePublic{bob.Public()}) }) // may refuse, must not crash
		wg.Go(func() {
			time.Sleep(time.Duration(round) * 30 * time.Millisecond)
			host.Close()
			_ = host.Revoke([]key.NodePublic{bob.Public()})
		})
		wg.Go(func() { ended(t, c, 10*time.Second, "a session on a closed server") })
	}
	wg.Wait()
}
