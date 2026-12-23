package integration

import (
	"context"
	"encoding/binary"
	"errors"
	"io"
	"net"
	"net/http"
	"net/http/httptest"
	"net/netip"
	"sync"
	"sync/atomic"
	"syscall"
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

// A game may open new connections at any moment, also while the host revokes
// somebody else. They must work, and must not cost the player the old ones.
func TestRevokeDoesNotDisturbOthersConnecting(t *testing.T) {
	alice, bob := key.NewNode(), key.NewNode()
	host, _ := startGame(t, startRelay(t), games.Custom, games.TCP, 7000, tcpEcho(t), alice.Public(), bob.Public())
	bobClient := rawClient(t, host, bob)
	bobConn, err := dialPort(bobClient, 7000, 15*time.Second)
	if err != nil {
		t.Fatal(err)
	}
	if err := echoOnce(bobConn, "playing", 5*time.Second); err != nil {
		t.Fatal(err)
	}
	tun, err := transport.Join(context.Background(), desktopOpts(host.Addr(), games.TCP, 7000, alice, true))
	if err != nil {
		t.Fatal(err)
	}
	defer tun.Stop()
	original, err := net.Dial("tcp", tun.Status().LocalAddr)
	if err != nil {
		t.Fatal(err)
	}
	defer original.Close()
	if err := echoOnce(original, "before", 5*time.Second); err != nil {
		t.Fatal(err)
	}

	revoked := make(chan error, 1)
	go func() { revoked <- host.Revoke([]key.NodePublic{bob.Public()}) }()
	ended(t, bobConn, 5*time.Second, "the revoked device's session") // the revocation is now under way
	var wg sync.WaitGroup
	for range 2 {
		wg.Go(func() {
			c, err := net.Dial("tcp", tun.Status().LocalAddr)
			if err != nil {
				t.Error(err)
				return
			}
			defer c.Close()
			if err := echoOnce(c, "new", 10*time.Second); err != nil {
				t.Errorf("a new connection during the revocation failed: %v", err)
			}
		})
	}
	wg.Go(func() {
		if c, err := dialPort(bobClient, 7000, 2*time.Second); err == nil {
			c.Close()
			t.Error("the revoked device got a connection that looks accepted")
		}
	})
	if err := <-revoked; err != nil {
		t.Error(err)
	}
	wg.Wait()
	time.Sleep(2 * time.Second) // a replaced client would have ended the session by now
	if err := echoOnce(original, "after", 5*time.Second); err != nil {
		t.Fatalf("revoking bob ended alice's session: %v", err)
	}
	if n := tun.Status().Reconnects; n != 0 {
		t.Errorf("alice reconnected %d times", n)
	}
}

func TestRevokeForgetsWhenTheDevicePlayed(t *testing.T) {
	alice, bob := key.NewNode(), key.NewNode()
	host, peers := startGame(t, startRelay(t), games.Custom, games.TCP, 7000, tcpEcho(t), alice.Public(), bob.Public())
	for _, identity := range []key.NodePrivate{alice, bob} {
		c, err := dialPort(rawClient(t, host, identity), 7000, 15*time.Second)
		if err != nil {
			t.Fatal(err)
		}
		if err := echoOnce(c, "playing", 5*time.Second); err != nil {
			t.Fatal(err)
		}
	}
	if len(peers.Snapshot()) != 2 {
		t.Fatal("both devices should count as having played")
	}
	if err := host.Revoke([]key.NodePublic{bob.Public()}); err != nil {
		t.Fatal(err)
	}
	if got := peers.Snapshot(); len(got) != 1 || got[alice.Public().String()].IsZero() {
		t.Fatalf("%d devices listed after the revocation, want only alice", len(got))
	}
}

// silentDest is an address that never answers a connection attempt, like a game
// machine that is switched off: a listener whose backlog is full.
func silentDest(t *testing.T) netip.AddrPort {
	t.Helper()
	fd, err := syscall.Socket(syscall.AF_INET, syscall.SOCK_STREAM, 0)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { syscall.Close(fd) })
	if err := syscall.Bind(fd, &syscall.SockaddrInet4{Addr: [4]byte{127, 0, 0, 1}}); err != nil {
		t.Fatal(err)
	}
	if err := syscall.Listen(fd, 0); err != nil {
		t.Fatal(err)
	}
	name, err := syscall.Getsockname(fd)
	if err != nil {
		t.Fatal(err)
	}
	addr := netip.AddrPortFrom(netip.AddrFrom4([4]byte{127, 0, 0, 1}), uint16(name.(*syscall.SockaddrInet4).Port))
	for range 8 {
		c, err := net.DialTimeout("tcp4", addr.String(), 300*time.Millisecond)
		if err != nil {
			return addr
		}
		t.Cleanup(func() { c.Close() })
	}
	t.Fatal("the listener never filled up")
	return addr
}

// promptly fails if a revocation waited for something that ends by itself after
// five seconds, which is within its limit: the game's dial timeout, or Tailcat
// waiting for the device. A normal one takes about a third of a second.
func promptly(t *testing.T, started time.Time) {
	t.Helper()
	if took := time.Since(started); took > 3*time.Second {
		t.Fatalf("the revocation took %v", took)
	}
}

// A device can be waiting on a game that does not answer. Revoking it must not
// wait too, because giving up restarts the game for everyone.
func TestRevokeCancelsWorkForAnUnresponsiveGame(t *testing.T) {
	relay := startRelay(t)
	quick := func(t *testing.T, host *transport.GameServer, device key.NodePrivate) {
		t.Helper()
		if host.Stats().Active != 1 {
			t.Fatalf("active = %d, want one connection waiting for the game", host.Stats().Active)
		}
		started := time.Now()
		if err := host.Revoke([]key.NodePublic{device.Public()}); err != nil {
			t.Fatalf("after %v: %v", time.Since(started), err)
		}
		promptly(t, started)
	}
	t.Run("dial", func(t *testing.T) {
		alice, bob := key.NewNode(), key.NewNode()
		host, _ := startGame(t, relay, games.Custom, games.TCP, 7000, silentDest(t), alice.Public(), bob.Public())
		c, err := dialPort(rawClient(t, host, bob), 7000, 15*time.Second)
		if err != nil {
			t.Fatal(err)
		}
		time.Sleep(300 * time.Millisecond)
		quick(t, host, bob)
		ended(t, c, 3*time.Second, "the revoked device's connection")
	})
	t.Run("bedrock signaling", func(t *testing.T) {
		asked := make(chan struct{}, 1)
		release := make(chan struct{})
		upstream := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
			asked <- struct{}{}
			select {
			case <-r.Context().Done():
			case <-release:
			}
		}))
		defer upstream.Close()
		defer close(release)
		alice, bob := key.NewNode(), key.NewNode()
		host, _ := startGame(t, relay, games.MinecraftBedrock, games.UDP, 19132, upstream.Listener.Addr().(*net.TCPAddr).AddrPort(), alice.Public(), bob.Public())
		c, err := dialPort(rawClient(t, host, bob), 19132, 15*time.Second)
		if err != nil {
			t.Fatal(err)
		}
		request := []byte(`{"Method":"GET","URI":"/v1/join"}`)
		if _, err := c.Write(append(binary.BigEndian.AppendUint32(nil, uint32(len(request))), request...)); err != nil {
			t.Fatal(err)
		}
		select {
		case <-asked:
		case <-time.After(10 * time.Second):
			t.Fatal("the request never reached the game")
		}
		quick(t, host, bob)
	})
}

// After a session, Tailcat waits up to five seconds for the device to confirm
// the end of the connection. A device that has gone, or stays silent on purpose,
// must not make its own revocation fail: that would disconnect everyone.
func TestRevokeDoesNotWaitForTheDeviceToSayGoodbye(t *testing.T) {
	relayOnly(t)
	ln, err := net.Listen("tcp4", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	defer ln.Close()
	left, closeGame := make(chan struct{}), make(chan struct{})
	go func() {
		c, err := ln.Accept()
		if err != nil {
			return
		}
		defer c.Close()
		_, _ = io.Copy(c, c)
		close(left)
		<-closeGame
	}()
	alice, bob := key.NewNode(), key.NewNode()
	host, _ := startGame(t, startRelay(t), games.Custom, games.TCP, 7000, ln.Addr().(*net.TCPAddr).AddrPort(), alice.Public(), bob.Public())
	addr, link := throughLink(t, host.Addr())
	cl := &tailcat.Client{Server: addr, Key: bob, Logf: quietLogf(t)}
	defer cl.Close()
	c, err := dialPort(cl, 7000, 15*time.Second)
	if err != nil {
		t.Fatal(err)
	}
	if err := echoOnce(c, "playing", 5*time.Second); err != nil {
		t.Fatal(err)
	}
	// Bob leaves and vanishes before the host can end its side.
	if err := c.(interface{ CloseWrite() error }).CloseWrite(); err != nil {
		t.Fatal(err)
	}
	select {
	case <-left:
	case <-time.After(5 * time.Second):
		t.Fatal("the game never saw the player leave")
	}
	link.interrupt(true)
	close(closeGame)
	time.Sleep(200 * time.Millisecond)
	if host.Stats().Active != 1 {
		t.Fatal("this test needs a session that is waiting for the device")
	}
	started := time.Now()
	if err := host.Revoke([]key.NodePublic{bob.Public()}); err != nil {
		t.Fatal(err)
	}
	promptly(t, started)
	if n := host.Stats().Active; n != 0 {
		t.Fatalf("%d sessions left", n)
	}
}
