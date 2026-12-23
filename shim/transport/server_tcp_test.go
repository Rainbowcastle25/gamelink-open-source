package transport

import (
	"io"
	"net"
	"net/netip"
	"sync"
	"testing"
	"time"

	"tailscale.com/types/key"

	"github.com/gamelink-project/gamelink/shim/games"
)

// Models Tailcat's documented asynchronous handshake: the handler receives a
// connection before RemoteAddr becomes available.
type pendingPeerConn struct {
	net.Conn
	peer    net.Addr
	ready   chan struct{}
	checked chan struct{}
	once    sync.Once
}

func (c *pendingPeerConn) RemoteAddr() net.Addr {
	var addr net.Addr
	select {
	case <-c.ready:
		addr = c.peer
	default:
	}
	c.once.Do(func() { close(c.checked) })
	return addr
}

func TestTCPHandlerAwaitsPeerBeforeAuthorization(t *testing.T) {
	ln, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	defer ln.Close()
	go func() {
		c, err := ln.Accept()
		if err == nil {
			defer c.Close()
			_, _ = io.WriteString(c, "server-first")
		}
	}()
	device := key.NewNode().Public()
	g := &GameServer{
		opts: ServerOptions{Protocol: games.TCP, TunnelPort: 25565,
			Dest: ln.Addr().(*net.TCPAddr).AddrPort(), MaxSessions: 1, DialTimeout: time.Second},
		allowed: map[netip.Addr]key.NodePublic{PeerAddr(device): device},
		conns:   newConnSet(), stopping: make(chan struct{}), logf: func(string, string) {},
	}
	server, client := net.Pipe()
	defer client.Close()
	defer server.Close()
	pending := &pendingPeerConn{Conn: server,
		peer:  &net.TCPAddr{IP: net.IP(PeerAddr(device).AsSlice()), Port: 12345},
		ready: make(chan struct{}), checked: make(chan struct{})}
	done := make(chan struct{})
	go func() { defer close(done); g.onTCP(25565)(pending) }()
	<-pending.checked
	close(pending.ready)
	_ = client.SetReadDeadline(time.Now().Add(2 * time.Second))
	got := make([]byte, len("server-first"))
	if _, err := io.ReadFull(client, got); err != nil {
		t.Fatalf("approved pending handshake lost server-first response: %v", err)
	}
	if string(got) != "server-first" || g.Stats().Denied != 0 {
		t.Fatalf("response=%q stats=%+v", got, g.Stats())
	}
	client.Close()
	select {
	case <-done:
	case <-time.After(2 * time.Second):
		t.Fatal("TCP handler did not clean up")
	}
}

func TestPendingTCPHandshakeBoundedAndCancelled(t *testing.T) {
	for _, stop := range []bool{false, true} {
		name := "timeout"
		if stop {
			name = "shutdown"
		}
		t.Run(name, func(t *testing.T) {
			g := &GameServer{opts: ServerOptions{Protocol: games.TCP, TunnelPort: 25565,
				MaxSessions: 1, DialTimeout: 200 * time.Millisecond},
				conns: newConnSet(), stopping: make(chan struct{}), logf: func(string, string) {}}
			if stop {
				g.opts.DialTimeout = time.Hour
			}
			server, client := net.Pipe()
			defer server.Close()
			defer client.Close()
			pending := &pendingPeerConn{Conn: server, ready: make(chan struct{}), checked: make(chan struct{})}
			done := make(chan struct{})
			go func() { defer close(done); g.onTCP(25565)(pending) }()
			<-pending.checked
			if g.Stats().Active != 1 || g.admit() {
				t.Fatal("pending handshake did not reserve the only session slot")
			}
			if stop {
				close(g.stopping)
				g.conns.closeAll()
			}
			select {
			case <-done:
			case <-time.After(time.Second):
				t.Fatal("pending handshake was not bounded/cancelled")
			}
			if g.Stats().Active != 0 || g.conns.len() != 0 {
				t.Fatalf("pending handshake leaked: %+v", g.Stats())
			}
		})
	}
}

func TestServerRejectsNewHandlersWhileDraining(t *testing.T) {
	g := &GameServer{opts: ServerOptions{Protocol: games.TCP, TunnelPort: 25565}, stopping: make(chan struct{})}
	if g.onTCP(25565) == nil {
		t.Fatal("TCP handler missing before shutdown")
	}
	close(g.stopping)
	if g.onTCP(25565) != nil {
		t.Fatal("new TCP handshake accepted during shutdown drain")
	}
	g.opts.Protocol = games.UDP
	if g.onUDP(25565) != nil {
		t.Fatal("new UDP flow accepted during shutdown drain")
	}
}

// While a device is being revoked, no handshake may be answered: the host
// cannot tell whose it is. Everyone else's must work afterwards.
func TestNewConnectionsWaitForARevocation(t *testing.T) {
	for _, outcome := range []string{"revoked", "failed", "server closed"} {
		t.Run(outcome, func(t *testing.T) {
			g := &GameServer{opts: ServerOptions{Protocol: games.TCP, TunnelPort: 25565},
				stopping: make(chan struct{}), revoking: make(chan struct{})}
			if g.onTCP(1) != nil {
				t.Fatal("served another port")
			}
			// The revoked device may open many. They must not use up a limit
			// that then refuses somebody else.
			const waiting = 500
			answers := make(chan bool, waiting)
			for range waiting {
				go func() { answers <- g.onTCP(25565) != nil }()
			}
			select {
			case accepted := <-answers:
				t.Fatalf("a handshake did not wait for the revocation: accepted = %v", accepted)
			case <-time.After(100 * time.Millisecond):
			}
			if outcome == "server closed" {
				close(g.stopping)
			} else {
				g.allowMu.Lock()
				done := g.revoking
				g.revoking, g.revokeFailed = nil, outcome == "failed"
				g.allowMu.Unlock()
				close(done)
			}
			for range waiting {
				select {
				case accepted := <-answers:
					if accepted != (outcome == "revoked") {
						t.Fatalf("accepted = %v", accepted)
					}
				case <-time.After(5 * time.Second):
					t.Fatal("a waiting connection was not released")
				}
			}
		})
	}
}

// After a failed revocation the server refuses everyone until it is replaced. A
// second revocation that was queued behind it must not open it again.
func TestFailedRevocationIsFinal(t *testing.T) {
	alice, bob := key.NewNode().Public(), key.NewNode().Public()
	g := &GameServer{opts: ServerOptions{Protocol: games.TCP, TunnelPort: 25565},
		allowed:  map[netip.Addr]key.NodePublic{PeerAddr(alice): alice, PeerAddr(bob): bob},
		stopping: make(chan struct{}), revokeFailed: true}
	if err := g.Revoke([]key.NodePublic{bob}); err == nil {
		t.Fatal("a server that must be replaced accepted another revocation")
	}
	if g.onTCP(25565) != nil {
		t.Fatal("answered a handshake after a failed revocation")
	}
}

// revokedOnCall is a connection whose device is revoked at the nth look at its
// address, which places the revocation between two steps of the handler.
type revokedOnCall struct {
	net.Conn
	peer   net.Addr
	calls  int
	at     int
	revoke func()
}

func (c *revokedOnCall) RemoteAddr() net.Addr {
	if c.calls++; c.calls == c.at {
		c.revoke()
	}
	return c.peer
}

// The access check and the registration that lets Revoke end a session are
// separate steps, so registration has to check again.
func TestRevocationBetweenTheStepsOfAdmission(t *testing.T) {
	ln, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	defer ln.Close()
	go func() {
		for {
			c, err := ln.Accept()
			if err != nil {
				return
			}
			_, _ = io.WriteString(c, "game")
		}
	}()
	device := key.NewNode().Public()
	peer := &net.TCPAddr{IP: net.IP(PeerAddr(device).AsSlice()), Port: 12345}
	for name, at := range map[string]int{"never": 0, "after authorization": 2, "before the dial": 3, "after the dial": 4} {
		t.Run(name, func(t *testing.T) {
			g := &GameServer{
				opts: ServerOptions{Protocol: games.TCP, TunnelPort: 25565,
					Dest: ln.Addr().(*net.TCPAddr).AddrPort(), MaxSessions: 1, DialTimeout: time.Second},
				allowed: map[netip.Addr]key.NodePublic{PeerAddr(device): device},
				conns:   newConnSet(), stopping: make(chan struct{}), logf: func(string, string) {},
			}
			server, client := net.Pipe()
			defer client.Close()
			c := &revokedOnCall{Conn: server, peer: peer, at: at, revoke: func() {
				g.allowMu.Lock()
				g.allowed = map[netip.Addr]key.NodePublic{}
				g.allowMu.Unlock()
			}}
			done := make(chan struct{})
			go func() { defer close(done); g.onTCP(25565)(c) }()
			_ = client.SetReadDeadline(time.Now().Add(5 * time.Second))
			n, err := io.ReadFull(client, make([]byte, 4))
			if at == 0 {
				if err != nil {
					t.Fatalf("an approved device was not served: %v", err)
				}
				client.Close()
				g.conns.closeAll()
			} else if n != 0 || err != io.EOF {
				t.Fatalf("a revoked device was served: %d bytes, %v", n, err)
			}
			select {
			case <-done:
			case <-time.After(5 * time.Second):
				t.Fatal("the handler kept the revoked device's session")
			}
			if c.calls < at {
				t.Fatalf("the handler looked %d times, so step %d was not tested", c.calls, at)
			}
		})
	}
}
