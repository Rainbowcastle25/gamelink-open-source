package transport

import (
	"context"
	"errors"
	"fmt"
	"maps"
	"net"
	"net/netip"
	"sync"
	"sync/atomic"
	"time"

	"github.com/tailscale/tailcat"
	"golang.org/x/time/rate"
	"tailscale.com/tailcfg"
	"tailscale.com/types/key"
	"tailscale.com/types/logger"
	"tailscale.com/wgengine/filter"

	"github.com/gamelink-project/gamelink/shim/bedrock"
	"github.com/gamelink-project/gamelink/shim/games"
)

// ErrNoApprovedDevices is returned when a game has no approved devices and
// knock-only mode is disabled.
var ErrNoApprovedDevices = errors.New("game has no approved devices; refusing to start it")

// ServerOptions configures one exposed game.
type ServerOptions struct {
	ID         string
	Game       games.Type
	Protocol   games.Protocol
	TunnelPort uint16         // the single port reachable through the tunnel
	Dest       netip.AddrPort // where connections are forwarded
	Private    key.NodePrivate
	PSK        tailcat.PresharedKey
	Region     *tailcfg.DERPRegion // pinned relay region; avoids any DERP map fetch
	Approved   []key.NodePublic
	// CollectRequests records refused peers. With an empty approval list it
	// starts in knock-only mode, with no admitted peers or served game ports.
	CollectRequests bool
	ExpiresAt       time.Time
	// ConsoleBridge explicitly replaces the normal single-protocol forwarder
	// with both authenticated control and media handlers on TunnelPort.
	ConsoleBridge ConsoleBridgeHandler
	// Bedrock media destinations are pinned independently of TCP signaling.
	// Zero defaults to the configured destination port (single-port BDS).
	BedrockMediaPortFirst, BedrockMediaPortLast uint16

	// Logf receives Tailcat's own log output. It must already be redacted.
	// Nil discards it.
	Logf logger.Logf
	// Event, if set, receives human-readable events (denials, dial failures).
	Event func(kind, msg string)

	// AllowTCPDial optionally gates each new TCP connection to Dest.
	AllowTCPDial func() bool

	// Peers optionally records authorized gameplay sessions.
	Peers *PeerActivity

	MaxSessions    int           // concurrent TCP connections / UDP flows (default 256)
	DialTimeout    time.Duration // time allowed to reach Dest (default 5s)
	UDPIdleTimeout time.Duration // idle UDP flow lifetime (default tailcat's 2 min)
}

// ConsoleBridgeHandler owns a bridge's control and media state. Methods must
// return when their connection is closed; Close releases all bridge resources.
type ConsoleBridgeHandler interface {
	HandleTCP(net.Conn)
	HandleUDP(tailcat.ConnPacketConn)
	Close() error
}

// ServerStats are the counters of a running GameServer.
type ServerStats struct {
	Active        int   `json:"active"`
	Accepted      int64 `json:"accepted"`
	Denied        int64 `json:"denied"`
	DialFailures  int64 `json:"dialFailures"`
	OversizeDrops int64 `json:"oversizeDrops"`
	Overloaded    int64 `json:"overloaded"`
}

// GameServer exposes one game port through its own Tailcat identity to exactly
// the approved devices. Bedrock also serves authenticated TCP signaling.
type GameServer struct {
	opts    ServerOptions
	srv     *tailcat.Server
	allowMu sync.RWMutex
	allowed map[netip.Addr]key.NodePublic
	conns   *connSet
	logf    func(kind, msg string)

	active     atomic.Int64
	accepted   atomic.Int64
	denied     atomic.Int64
	dialFails  atomic.Int64
	oversize   atomic.Int64
	overloaded atomic.Int64
	probes     atomic.Int64

	revokeMu     sync.Mutex    // one revocation at a time
	revoking     chan struct{} // closed when the current one finishes; guarded by allowMu
	revokeFailed bool          // the server must be replaced; guarded by allowMu

	wg          sync.WaitGroup
	closeOnce   sync.Once
	stopping    chan struct{}
	dialLog     rateLimited
	sizeLog     rateLimited
	denyLog     rateLimited
	requests    joinRequests
	bedrockHost *bedrock.Host
}

// StartGameServer starts a Tailcat server for one game. It fails with
// ErrNoApprovedDevices if there are no approved devices and knocks are off.
func StartGameServer(opts ServerOptions) (*GameServer, error) {
	knockOnly := len(opts.Approved) == 0
	if knockOnly && !opts.CollectRequests {
		return nil, ErrNoApprovedDevices
	}
	if !opts.ExpiresAt.IsZero() && !time.Now().Before(opts.ExpiresAt) {
		return nil, errors.New("game invitation has expired")
	}
	if !opts.Protocol.Valid() {
		return nil, fmt.Errorf("invalid protocol %q", opts.Protocol)
	}
	if opts.TunnelPort == 0 {
		return nil, errors.New("tunnel port is required")
	}
	if !opts.Dest.IsValid() || opts.Dest.Port() == 0 {
		return nil, errors.New("destination is required")
	}
	if opts.Private.IsZero() || opts.PSK.IsZero() || opts.Region == nil {
		return nil, errors.New("server identity is incomplete (private key, pre-shared key and relay region are required)")
	}
	for _, k := range opts.Approved {
		if k.IsZero() {
			return nil, errors.New("approved list contains a zero key")
		}
	}
	if opts.MaxSessions <= 0 {
		opts.MaxSessions = 256
	}
	if opts.DialTimeout <= 0 {
		opts.DialTimeout = 5 * time.Second
	}

	g := &GameServer{
		opts:     opts,
		allowed:  make(map[netip.Addr]key.NodePublic, len(opts.Approved)),
		conns:    newConnSet(),
		stopping: make(chan struct{}),
		logf:     func(kind, msg string) {},
		dialLog:  rateLimited{interval: 10 * time.Second},
		sizeLog:  rateLimited{interval: 10 * time.Second},
		denyLog:  rateLimited{interval: 10 * time.Second},
	}
	if opts.Event != nil {
		g.logf = opts.Event
	}
	if opts.CollectRequests {
		g.requests.newKeys = rate.NewLimiter(4, 8)
		g.requests.pending = make(map[key.NodePublic]JoinRequest)
	}
	if !knockOnly && opts.Game == games.MinecraftBedrock && opts.ConsoleBridge == nil {
		if opts.Protocol != games.UDP {
			return nil, errors.New("Bedrock requires UDP gameplay")
		}
		host, err := bedrock.NewHost(opts.Dest, opts.BedrockMediaPortFirst, opts.BedrockMediaPortLast)
		if err != nil {
			return nil, err
		}
		g.bedrockHost = host
	}
	for _, k := range opts.Approved {
		g.allowed[PeerAddr(k)] = k
	}

	port := filter.PortRange{First: opts.TunnelPort, Last: opts.TunnelPort}
	s := &tailcat.Server{
		Key:          opts.Private,
		PresharedKey: opts.PSK,
		Region:       opts.Region,
		Logf:         orDiscard(opts.Logf),
		// Layer 1: Tailcat itself ignores every key this hook refuses. In
		// knock-only mode the approved set is empty, so it refuses everyone.
		AllowClient: g.allowClient,
		// Layer 2: the packet filter admits only the one served port, for one
		// protocol. The other protocol gets an empty (non-nil) list = none.
		ServedTCPPorts: []filter.PortRange{},
		ServedUDPPorts: []filter.PortRange{},
		UDPIdleTimeout: opts.UDPIdleTimeout,
		// OnTCPForward / OnUDPForward / AllowProxy are deliberately never set:
		// that would make this server an exit node.
	}
	// In knock-only mode both filters remain empty and both handlers stay nil.
	if !knockOnly {
		bridge := opts.ConsoleBridge != nil || g.bedrockHost != nil
		if bridge || opts.Protocol == games.TCP {
			s.ServedTCPPorts = []filter.PortRange{port}
			s.OnTCP = g.onTCP
		}
		if bridge || opts.Protocol == games.UDP {
			s.ServedUDPPorts = []filter.PortRange{port}
			s.OnUDP = g.onUDP
		}
	}
	g.srv = s // handlers can run before Start returns
	if err := startTailcat(s); err != nil {
		if g.bedrockHost != nil {
			g.bedrockHost.Close()
		}
		return nil, fmt.Errorf("start tailcat server: %w", err)
	}
	if !opts.ExpiresAt.IsZero() {
		go func() {
			timer := time.NewTimer(time.Until(opts.ExpiresAt))
			defer timer.Stop()
			select {
			case <-timer.C:
				g.Close()
			case <-g.stopping:
			}
		}()
	}
	return g, nil
}

// startTailcat is the only place a Tailcat server is started. Tailcat admits
// every client when AllowClient is nil, so a server without one never starts.
func startTailcat(s *tailcat.Server) error {
	if s.AllowClient == nil {
		return errors.New("refusing to start without an access check")
	}
	return s.Start()
}

// allowClient decides whether Tailcat answers a device at all. The relay has
// authenticated the key, but no WireGuard peer exists yet and a refused device
// gets no reply. Refusals are also how a device asks to join.
func (g *GameServer) allowClient(peer key.NodePublic) bool {
	select {
	case <-g.stopping:
		return false
	default:
	}
	if peer.IsZero() || g.expired() {
		return false
	}
	g.allowMu.RLock()
	approved := g.allowed[PeerAddr(peer)] == peer
	g.allowMu.RUnlock()
	if approved {
		return true
	}
	g.denied.Add(1)
	if g.requests.newKeys != nil {
		g.requests.record(peer, time.Now().UTC())
	}
	g.logRefusal()
	return false
}

func (g *GameServer) expired() bool {
	return !g.opts.ExpiresAt.IsZero() && !time.Now().Before(g.opts.ExpiresAt)
}

// Addr returns the server's full Tailcat address (a secret).
func (g *GameServer) Addr() tailcat.Addr { return g.srv.TailcatAddr() }

// Stats returns a snapshot of the counters.
func (g *GameServer) Stats() ServerStats {
	return ServerStats{
		Active: int(g.active.Load()), Accepted: g.accepted.Load(), Denied: g.denied.Load(),
		DialFailures: g.dialFails.Load(), OversizeDrops: g.oversize.Load(), Overloaded: g.overloaded.Load(),
	}
}

// Connected returns when each approved device last started to play.
func (g *GameServer) Connected() map[string]time.Time { return g.opts.Peers.Snapshot() }

// AddApproved grows the allowlist of a serving game. The first approval still
// requires a fresh server with game ports and handlers enabled.
func (g *GameServer) AddApproved(keys []key.NodePublic) error {
	for _, k := range keys {
		if k.IsZero() {
			return errors.New("approved list contains a zero key")
		}
	}
	g.allowMu.Lock()
	defer g.allowMu.Unlock()
	select {
	case <-g.stopping:
		return errors.New("game server is stopping")
	default:
	}
	if g.expired() || len(g.allowed) == 0 {
		return errors.New("game server is not serving")
	}
	for _, k := range keys {
		g.allowed[PeerAddr(k)] = k
	}
	return nil
}

// Revoke ends the access of some approved devices and leaves the others'
// sessions alone. It returns nil only when every session of the revoked devices
// has ended and Tailcat has dropped them. After an error the caller must Close
// this server and start a new one, which is also how the last device is removed.
func (g *GameServer) Revoke(keys []key.NodePublic) (err error) {
	g.revokeMu.Lock()
	defer g.revokeMu.Unlock()
	g.allowMu.Lock()
	select {
	case <-g.stopping:
		g.allowMu.Unlock()
		return errors.New("game server is stopping")
	default:
	}
	if g.revokeFailed {
		g.allowMu.Unlock()
		return errors.New("an earlier revocation failed, so this server must be replaced")
	}
	remaining := maps.Clone(g.allowed)
	for _, k := range keys {
		if k.IsZero() || g.allowed[PeerAddr(k)] != k {
			g.allowMu.Unlock()
			return errors.New("device is not approved on this server")
		}
		delete(remaining, PeerAddr(k))
	}
	if len(remaining) == 0 {
		g.allowMu.Unlock()
		return errors.New("a game without approved devices needs a new server")
	}
	// From here on nothing new is admitted for these devices, and claim has
	// registered everything that was admitted before. awaitRevocation holds
	// all new TCP connections until Tailcat has dropped the devices.
	done := make(chan struct{})
	g.revoking = done
	g.allowed = remaining
	g.allowMu.Unlock()
	defer func() {
		g.allowMu.Lock()
		g.revoking, g.revokeFailed = nil, err != nil
		g.allowMu.Unlock()
		close(done)
	}()

	open := 0
	for deadline := time.Now().Add(revokeTimeout); ; time.Sleep(5 * time.Millisecond) {
		left := 0
		for _, k := range keys {
			left += g.conns.closePeer(PeerAddr(k))
		}
		if left == 0 {
			break
		}
		open += left
		if time.Now().After(deadline) {
			return errors.New("a revoked device's sessions did not end in time")
		}
	}
	g.opts.Peers.forget(keys)
	if open > 0 {
		// Let the device hear that its sessions ended, with time for one
		// retransmission. Nothing can be delivered once Tailcat drops it.
		time.Sleep(300 * time.Millisecond)
	}
	for _, k := range keys {
		g.srv.DisconnectClient(k)
	}
	return nil
}

// awaitRevocation holds a new TCP connection while a device is being revoked.
// Tailcat completes the handshakes of a connected device without saying who is
// calling, so answering one now could look like access to the revoked device.
// Its handshake is unanswered until Tailcat has dropped it, and any other
// device just connects a moment later. It reports false to refuse.
//
// Netstack already bounds how many handshakes one device can leave waiting. A
// smaller limit shared by all devices would let the revoked one use it up and
// lock the others out.
func (g *GameServer) awaitRevocation() bool {
	for {
		g.allowMu.RLock()
		done, failed := g.revoking, g.revokeFailed
		g.allowMu.RUnlock()
		if failed {
			return false
		}
		if done == nil {
			return true
		}
		select {
		case <-done:
		case <-g.stopping:
			return false
		}
	}
}

// peerWork is work done for a device that closing its connection does not
// interrupt, such as reaching the game.
type peerWork struct{ cancel context.CancelFunc }

func (w *peerWork) Close() error { w.cancel(); return nil }

// peerContext returns a context that ends when the device is revoked or the
// server closes. It reports false if the device has already been revoked.
func (g *GameServer) peerContext(remote net.Addr) (ctx context.Context, release func(), ok bool) {
	ctx, cancel := context.WithCancel(context.Background())
	work := &peerWork{cancel}
	if !g.claim(work, remote) {
		return nil, nil, false
	}
	return ctx, func() { g.conns.remove(work); cancel() }, true
}

// claim ties a connection to its device, so that a revocation can end it. It
// fails if the device was revoked since it was authorized.
func (g *GameServer) claim(c closer, remote net.Addr) bool {
	ip, ok := addrOf(remote)
	g.allowMu.RLock()
	defer g.allowMu.RUnlock()
	if _, approved := g.allowed[ip]; !ok || !approved {
		_ = c.Close()
		return false
	}
	return g.conns.addFor(c, ip)
}

// Close shuts the Tailcat server down and terminates every live session.
func (g *GameServer) Close() {
	g.closeOnce.Do(func() {
		g.allowMu.Lock()
		close(g.stopping)
		g.allowMu.Unlock()
		g.conns.closeAll()
		if g.bedrockHost != nil {
			g.bedrockHost.Close()
		}
		if g.opts.ConsoleBridge != nil {
			_ = g.opts.ConsoleBridge.Close()
		}
		// Netstack queues TCP FINs asynchronously. Keep the encrypted transport
		// alive long enough to deliver them before destroying its packet queues.
		// Active closers may remain in TIME-WAIT, so draining must be bounded.
		ctx, cancel := context.WithTimeout(context.Background(), 2*time.Second)
		_ = g.srv.DrainTCP(ctx)
		cancel()
		// Closing must never hold up the revocation of another game. This server
		// already refuses every device and its sessions are closed.
		if !closeWithin(tailcatCloseTimeout, g.srv) {
			g.logf("warning", "the tunnel did not shut down in time; leaving it to finish in the background")
		}
		done := make(chan struct{})
		go func() { g.wg.Wait(); close(done) }()
		select {
		case <-done:
		case <-time.After(3 * time.Second):
		}
	})
}

// authorize checks the tunnel-authenticated peer of a connection against the
// approved set (defence in depth on top of Tailcat's AllowClient).
func (g *GameServer) authorize(remote net.Addr) bool {
	if g.expired() {
		return false
	}
	ip, ok := addrOf(remote)
	if ok {
		g.allowMu.RLock()
		_, allowed := g.allowed[ip]
		g.allowMu.RUnlock()
		if allowed {
			return true
		}
	}
	g.denied.Add(1)
	g.logRefusal()
	// AllowClient is not asked again about a connected device. If one was being
	// admitted at the moment it was revoked, drop it here.
	if g.srv != nil {
		if k, known := g.srv.PeerKey(remote); known {
			g.srv.DisconnectClient(k)
		}
	}
	return false
}

func (g *GameServer) recordSession(remote net.Addr) {
	g.allowMu.RLock()
	defer g.allowMu.RUnlock()
	g.opts.Peers.recordSession(g.allowed, remote)
}

func (g *GameServer) logRefusal() {
	g.denyLog.do(func() { g.logf("security", "refused a connection from a peer that is not approved for this game") })
}

func (g *GameServer) admit() bool {
	if g.active.Add(1) > int64(g.opts.MaxSessions) {
		g.active.Add(-1)
		g.overloaded.Add(1)
		return false
	}
	g.accepted.Add(1)
	return true
}

func (g *GameServer) onTCP(port uint16) func(net.Conn) {
	if g.expired() {
		return nil
	}
	select {
	case <-g.stopping:
		return nil // reject new handshakes while existing TCP FINs drain
	default:
	}
	if port != g.opts.TunnelPort || (g.opts.ConsoleBridge == nil && g.bedrockHost == nil && g.opts.Protocol != games.TCP) {
		return nil // Tailcat answers with a reset
	}
	// Netstack asks on a goroutine of its own, before it answers the handshake.
	if !g.awaitRevocation() {
		return nil
	}
	return func(c net.Conn) {
		g.wg.Add(1)
		defer g.wg.Done()
		if !g.admit() {
			c.Close()
			return
		}
		defer g.active.Add(-1)
		if !g.conns.add(c) {
			return
		}
		defer g.conns.remove(c)
		if !g.authorizeTCP(c) || !g.claim(c, c.RemoteAddr()) {
			c.Close()
			return
		}
		if g.opts.ConsoleBridge != nil {
			defer c.Close()
			g.opts.ConsoleBridge.HandleTCP(c)
			return
		}
		ctx, release, ok := g.peerContext(c.RemoteAddr())
		if !ok {
			c.Close()
			return
		}
		defer release()
		if g.bedrockHost != nil {
			g.bedrockHost.Handle(ctx, c, func() { g.recordSession(c.RemoteAddr()) })
			return
		}
		if g.opts.AllowTCPDial != nil && !g.opts.AllowTCPDial() {
			c.Close()
			return
		}
		d := net.Dialer{Timeout: g.opts.DialTimeout}
		dst, err := d.DialContext(ctx, "tcp", g.opts.Dest.String())
		if ctx.Err() != nil {
			if err == nil {
				dst.Close()
			}
			c.Close()
			return
		}
		if err != nil {
			g.dialFails.Add(1)
			g.dialLog.do(func() { g.logf("warning", "cannot reach the game server at "+g.opts.Dest.String()+": "+err.Error()) })
			c.Close()
			return
		}
		if !g.claim(dst, c.RemoteAddr()) {
			c.Close()
			return
		}
		defer g.conns.remove(dst)
		game := newPlayConn(dst, g.opts.Game, func() { g.recordSession(c.RemoteAddr()) })
		g.proxy(ctx, c, game)
	}
}

// proxy connects a player to the game until both sides have finished, and
// closes both. Tailcat then waits up to five seconds for the player's device to
// confirm the end. Once ctx has ended, the device's access is over whether or
// not it answers, so do not wait for it: a silent device would otherwise make
// its own revocation time out.
func (g *GameServer) proxy(ctx context.Context, c net.Conn, game *playConn) {
	finished := make(chan struct{})
	go func() { defer close(finished); tailcat.ProxyConns(c, game) }()
	select {
	case <-finished:
		return
	case <-ctx.Done():
	}
	<-game.copied
}

// revokeTimeout bounds how long Revoke waits for a device's handlers. Their
// connections and requests are closed by then and nothing waits for the device
// or the game, so they only need processor time. Giving up disconnects every
// player, which makes a busy machine the reason for a generous limit. It stays
// below the eight seconds after which a held connection's caller gives up.
const revokeTimeout = 6 * time.Second

// Tailcat's netstack calls TCP handlers before the handshake necessarily
// finishes; gonet then returns a nil RemoteAddr. Await the address without
// consuming application bytes (server-first protocols must still work). Pending
// handshakes already occupy a session slot and are cancelled by server shutdown.
func (g *GameServer) authorizeTCP(c net.Conn) bool {
	if remote := c.RemoteAddr(); remote != nil {
		return g.authorize(remote)
	}
	timeout := time.NewTimer(g.opts.DialTimeout)
	defer timeout.Stop()
	tick := time.NewTicker(time.Millisecond)
	defer tick.Stop()
	for {
		select {
		case <-g.stopping:
			return false
		case <-timeout.C:
			return g.authorize(nil)
		case <-tick.C:
			if remote := c.RemoteAddr(); remote != nil {
				return g.authorize(remote)
			}
		}
	}
}

func (g *GameServer) onUDP(port uint16) func(tailcat.ConnPacketConn) {
	if g.expired() {
		return nil
	}
	select {
	case <-g.stopping:
		return nil
	default:
	}
	if port != g.opts.TunnelPort || (g.opts.ConsoleBridge == nil && g.opts.Protocol != games.UDP) {
		return nil
	}
	return g.handleUDP
}

func (g *GameServer) handleUDP(c tailcat.ConnPacketConn) {
	g.wg.Add(1)
	defer g.wg.Done()
	defer c.Close()
	if !g.authorize(c.RemoteAddr()) {
		return
	}
	if !g.claim(c, c.RemoteAddr()) {
		return
	}
	defer g.conns.remove(c)

	// A Factorio browser or GameLink check can ping before sending gameplay
	// traffic. Inspect the first datagram to keep these flows out of the
	// gameplay limit and out of the peer's last-connected timestamp.
	var buf []byte
	var n int
	first := g.opts.Game == games.Factorio && g.opts.ConsoleBridge == nil
	probe := false
	if first {
		buf = make([]byte, readBufSize)
		var err error
		n, err = c.Read(buf)
		if err != nil {
			return
		}
		probe = isFactorioPing(buf[:n])
	}
	if probe {
		const maxFactorioProbeFlows = 256
		if g.probes.Add(1) > maxFactorioProbeFlows {
			g.probes.Add(-1)
			g.overloaded.Add(1)
			return
		}
	} else if !g.admit() {
		return
	}
	defer func() {
		if probe {
			g.probes.Add(-1)
		} else {
			g.active.Add(-1)
		}
	}()

	if g.opts.ConsoleBridge != nil {
		g.opts.ConsoleBridge.HandleUDP(c)
		return
	}

	// One connected socket per tunnel flow so the game server sees each
	// client as a distinct endpoint, as it would on a LAN.
	dst, err := net.DialUDP("udp", nil, net.UDPAddrFromAddrPort(g.opts.Dest))
	if err != nil {
		g.dialFails.Add(1)
		g.dialLog.do(func() { g.logf("warning", "cannot open a socket to "+g.opts.Dest.String()+": "+err.Error()) })
		return
	}
	defer dst.Close()
	if !g.claim(dst, c.RemoteAddr()) {
		return
	}
	defer g.conns.remove(dst)

	if !probe {
		g.recordSession(c.RemoteAddr())
	}
	done := make(chan struct{})
	go func() { // game server -> client
		defer close(done)
		buf := make([]byte, readBufSize)
		for {
			n, err := dst.Read(buf)
			if err != nil {
				if isTransientUDPErr(err) {
					continue
				}
				c.Close()
				return
			}
			if n > MaxUDPPayload {
				// Never truncate, never fragment: drop and say so.
				g.oversize.Add(1)
				g.sizeLog.do(func() {
					g.logf("warning", fmt.Sprintf("dropped a %d-byte datagram from the game server: Tailcat carries at most %d bytes per datagram", n, MaxUDPPayload))
				})
				continue
			}
			if _, err := c.Write(buf[:n]); err != nil {
				dst.Close()
				return
			}
		}
	}()
	if buf == nil {
		buf = make([]byte, readBufSize)
	}
	for { // client -> game server
		if first {
			first = false
		} else {
			n, err = c.Read(buf)
			if err != nil {
				break
			}
		}
		if probe {
			if isFactorioPing(buf[:n]) {
				_ = c.SetReadDeadline(time.Now().Add(2 * factorioProbeTimeout))
			} else {
				if !g.admit() {
					break
				}
				probe = false
				g.probes.Add(-1)
				_ = c.SetReadDeadline(time.Time{})
				g.recordSession(c.RemoteAddr())
			}
		}
		if _, err := dst.Write(buf[:n]); err != nil && !isTransientUDPErr(err) {
			break
		}
	}
	dst.Close()
	<-done
}
