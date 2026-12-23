package integration

import (
	"context"
	"encoding/binary"
	"errors"
	"io"
	"net"
	"net/netip"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"github.com/tailscale/tailcat"
	"tailscale.com/envknob"
	"tailscale.com/types/key"

	"github.com/gamelink-project/gamelink/shim/games"
	"github.com/gamelink-project/gamelink/shim/transport"
)

// flakyLink is one player's internet connection to the relay. While it is down
// nothing gets through. A stalled link keeps its connections, as packet loss
// does; a cut link also drops them, as a restarted router does.
type flakyLink struct {
	ln     net.Listener
	target string

	mu    sync.Mutex
	up    chan struct{} // closed while traffic flows
	cut   bool
	conns map[net.Conn]struct{}
}

func newFlakyLink(t *testing.T, target string) *flakyLink {
	t.Helper()
	ln, err := net.Listen("tcp4", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	l := &flakyLink{ln: ln, target: target, up: make(chan struct{}), conns: map[net.Conn]struct{}{}}
	close(l.up)
	t.Cleanup(func() { ln.Close(); l.restore(); l.dropConns() })
	go func() {
		for {
			c, err := ln.Accept()
			if err != nil {
				return
			}
			go l.proxy(c)
		}
	}()
	return l
}

func (l *flakyLink) proxy(c net.Conn) {
	defer c.Close()
	l.mu.Lock()
	refused := l.cut
	l.mu.Unlock()
	if refused {
		return
	}
	d, err := net.Dial("tcp4", l.target)
	if err != nil {
		return
	}
	defer d.Close()
	l.mu.Lock()
	l.conns[c], l.conns[d] = struct{}{}, struct{}{}
	l.mu.Unlock()
	defer func() {
		l.mu.Lock()
		delete(l.conns, c)
		delete(l.conns, d)
		l.mu.Unlock()
	}()
	copyOne := func(dst, src net.Conn) {
		defer dst.Close()
		buf := make([]byte, 32*1024)
		for {
			n, err := src.Read(buf)
			if err != nil {
				return
			}
			l.mu.Lock()
			up := l.up
			l.mu.Unlock()
			<-up
			if _, err := dst.Write(buf[:n]); err != nil {
				return
			}
		}
	}
	go copyOne(c, d)
	copyOne(d, c)
}

func (l *flakyLink) dropConns() {
	l.mu.Lock()
	defer l.mu.Unlock()
	for c := range l.conns {
		c.Close()
	}
}

func (l *flakyLink) interrupt(cut bool) {
	l.mu.Lock()
	l.up, l.cut = make(chan struct{}), cut
	l.mu.Unlock()
	if cut {
		l.dropConns()
	}
}

func (l *flakyLink) restore() {
	l.mu.Lock()
	defer l.mu.Unlock()
	select {
	case <-l.up:
	default:
		close(l.up)
	}
	l.cut = false
}

// relayOnly makes every engine in this process and its children use the relay.
func relayOnly(t *testing.T) {
	envknob.Setenv("TS_DEBUG_ALWAYS_USE_DERP", "true")
	t.Cleanup(func() { envknob.Setenv("TS_DEBUG_ALWAYS_USE_DERP", "") })
}

// throughLink returns addr with its relay reached over a flaky link, so only
// the player holding the returned address is affected.
func throughLink(t *testing.T, addr tailcat.Addr) (tailcat.Addr, *flakyLink) {
	t.Helper()
	ci, err := tailcat.ParseAddr(addr)
	if err != nil {
		t.Fatal("invalid test address")
	}
	node := ci.Region[0].Nodes[0]
	link := newFlakyLink(t, netip.AddrPortFrom(netip.MustParseAddr("127.0.0.1"), uint16(node.DERPPort)).String())
	node.DERPPort = link.ln.Addr().(*net.TCPAddr).Port
	return ci.Addr(), link
}

// waitNoticed keeps the network down for 15 seconds and until the tunnel has
// noticed. That takes up to 15 seconds as well, and longer on a busy machine.
func waitNoticed(t *testing.T, tun *transport.Tunnel) {
	t.Helper()
	time.Sleep(15 * time.Second)
	waitTunnel(t, tun, transport.StateReconnecting, 15*time.Second)
}

// A short network drop must not end the game: the connection that was open
// before it carries on afterwards, whether or not the app may reconnect.
func TestShortNetworkDropKeepsTheGameSession(t *testing.T) {
	relayOnly(t)
	for _, tc := range []struct {
		name          string
		cut           bool
		autoReconnect bool
	}{
		{"packet loss", false, true},
		{"router restart", true, true},
		{"router restart without auto-reconnect", true, false},
	} {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			env := newAgentEnv(t, startRelay(t))
			env.addGame("g", games.Custom, games.TCP, 7000, tcpEcho(t))
			identity, pub := newKey()
			env.approve("g", pub, "player")
			env.serve()
			addr, link := throughLink(t, env.addr("g"))
			tun, err := transport.Join(context.Background(), desktopOpts(addr, games.TCP, 7000, identity, tc.autoReconnect))
			if err != nil {
				t.Fatal(err)
			}
			defer tun.Stop()
			c, err := net.Dial("tcp", tun.Status().LocalAddr)
			if err != nil {
				t.Fatal(err)
			}
			defer c.Close()
			if err := echoOnce(c, "before", 5*time.Second); err != nil {
				t.Fatal(err)
			}
			link.interrupt(tc.cut)
			if _, err := io.WriteString(c, "during"); err != nil {
				t.Fatal(err)
			}
			waitNoticed(t, tun)
			link.restore()
			restored := time.Now()
			c.SetReadDeadline(time.Now().Add(40 * time.Second))
			got := make([]byte, 6)
			if _, err := io.ReadFull(c, got); err != nil || string(got) != "during" {
				t.Fatalf("the drop ended the game session: %q, %v", got, err)
			}
			t.Logf("resumed after %v", time.Since(restored).Round(time.Millisecond))
			waitTunnel(t, tun, transport.StateConnected, 20*time.Second)
			t.Logf("connected after %v", time.Since(restored).Round(time.Millisecond))
			// A late replacement would still end the session.
			time.Sleep(6 * time.Second)
			if err := echoOnce(c, "after", 5*time.Second); err != nil {
				t.Fatalf("the session ended after the network returned: %v", err)
			}
			if st := tun.Status(); st.Reconnects != 1 {
				t.Errorf("reconnects = %d, want 1", st.Reconnects)
			}
		})
	}
	t.Run("UDP source address", testDropKeepsTheUDPSource)
	t.Run("host refuses new connections", testDropWhileTheHostRefuses)
}

// After a drop the tunnel proves itself with a new connection. A host that
// refuses it has answered, which is proof enough to keep the open session.
func testDropWhileTheHostRefuses(t *testing.T) {
	t.Parallel()
	identity := key.NewNode()
	hostAddr, refusing := refusingHost(t, identity)
	addr, link := throughLink(t, hostAddr)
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
	if err := echoOnce(c, "before", 5*time.Second); err != nil {
		t.Fatal(err)
	}
	refusing.Store(true)
	link.interrupt(false)
	waitNoticed(t, tun)
	link.restore()
	waitTunnel(t, tun, transport.StateConnected, 30*time.Second)
	if err := echoOnce(c, "after", 10*time.Second); err != nil {
		t.Fatalf("the open session ended: %v", err)
	}
}

// UDP games identify a player by address, so the game server must keep seeing
// the same one after a short drop.
func testDropKeepsTheUDPSource(t *testing.T) {
	t.Parallel()
	game, sources := udpSources(t)
	identity := key.NewNode()
	host, _ := startGame(t, startRelay(t), games.Custom, games.UDP, 7000, game, identity.Public())
	addr, link := throughLink(t, host.Addr())
	tun, err := transport.Join(context.Background(), desktopOpts(addr, games.UDP, 7000, identity, true))
	if err != nil {
		t.Fatal(err)
	}
	defer tun.Stop()
	player := newUDPPlayer(t, tun.Status().LocalAddr)
	player.waitReply(t, 10*time.Second)
	link.interrupt(true)
	waitNoticed(t, tun)
	link.restore()
	waitTunnel(t, tun, transport.StateConnected, 30*time.Second)
	player.waitReply(t, 10*time.Second)
	time.Sleep(6 * time.Second)
	player.waitReply(t, 5*time.Second)
	if n := sources(); n != 1 {
		t.Fatalf("the game server saw %d addresses for one player", n)
	}
}

// A restarted host has lost the old encrypted session. The player keeps
// sending throughout, as a game does.
func TestRelayedUDPGameRecoversFromAgentRestart(t *testing.T) {
	relayOnly(t)
	env := newAgentEnv(t, startRelay(t))
	env.addGame("g", games.Custom, games.UDP, 7000, udpEcho(t))
	identity, pub := newKey()
	env.approve("g", pub, "player")
	env.serve()
	tun, err := transport.Join(context.Background(), desktopOpts(env.addr("g"), games.UDP, 7000, identity, true))
	if err != nil {
		t.Fatal(err)
	}
	defer tun.Stop()
	player := newUDPPlayer(t, tun.Status().LocalAddr)
	player.waitReply(t, 10*time.Second)
	env.stop()
	env.serve()
	env.addr("g")
	started := time.Now()
	player.waitReply(t, 30*time.Second)
	t.Logf("recovered %v after the restart", time.Since(started).Round(time.Millisecond))
}

// udpSources is a UDP echo game that counts the addresses it hears from.
func udpSources(t *testing.T) (netip.AddrPort, func() int) {
	t.Helper()
	pc, err := net.ListenUDP("udp4", &net.UDPAddr{IP: net.IPv4(127, 0, 0, 1)})
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { pc.Close() })
	var mu sync.Mutex
	seen := map[netip.AddrPort]bool{}
	go func() {
		buf := make([]byte, 2048)
		for {
			n, src, err := pc.ReadFromUDPAddrPort(buf)
			if err != nil {
				return
			}
			mu.Lock()
			seen[src] = true
			mu.Unlock()
			pc.WriteToUDPAddrPort(buf[:n], src)
		}
	}()
	return pc.LocalAddr().(*net.UDPAddr).AddrPort(), func() int {
		mu.Lock()
		defer mu.Unlock()
		return len(seen)
	}
}

// udpPlayer sends 50 numbered datagrams a second from one socket.
type udpPlayer struct {
	sent, received atomic.Uint64
}

func newUDPPlayer(t *testing.T, addr string) *udpPlayer {
	t.Helper()
	c, err := net.Dial("udp4", addr)
	if err != nil {
		t.Fatal(err)
	}
	p := &udpPlayer{}
	done := make(chan struct{})
	t.Cleanup(func() { close(done); c.Close() })
	go func() {
		tick := time.NewTicker(20 * time.Millisecond)
		defer tick.Stop()
		for {
			select {
			case <-done:
				return
			case <-tick.C:
				c.Write(binary.BigEndian.AppendUint64(nil, p.sent.Add(1)))
			}
		}
	}()
	go func() {
		buf := make([]byte, 64)
		for {
			n, err := c.Read(buf)
			if errors.Is(err, net.ErrClosed) {
				return
			}
			if err == nil && n == 8 {
				p.received.Store(binary.BigEndian.Uint64(buf))
			}
		}
	}()
	return p
}

// waitReply waits for the answer to a datagram sent after this call.
func (p *udpPlayer) waitReply(t *testing.T, limit time.Duration) {
	t.Helper()
	after := p.sent.Load()
	for deadline := time.Now().Add(limit); time.Now().Before(deadline); time.Sleep(10 * time.Millisecond) {
		if p.received.Load() > after {
			return
		}
	}
	t.Fatalf("no reply to a new datagram within %v", limit)
}

func echoOnce(c net.Conn, msg string, limit time.Duration) error {
	c.SetDeadline(time.Now().Add(limit))
	defer c.SetDeadline(time.Time{})
	if _, err := io.WriteString(c, msg); err != nil {
		return err
	}
	got := make([]byte, len(msg))
	if _, err := io.ReadFull(c, got); err != nil {
		return err
	}
	if string(got) != msg {
		return errors.New("echo mismatch")
	}
	return nil
}
