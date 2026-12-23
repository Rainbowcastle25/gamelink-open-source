package main

import (
	"context"
	"errors"
	"maps"
	"net/netip"
	"sync"
	"time"

	"github.com/gamelink-project/gamelink/shim/gamehost"
	"github.com/gamelink-project/gamelink/shim/games"
	"github.com/gamelink-project/gamelink/shim/transport"
)

type hostedGame struct {
	Type       games.Type
	Protocol   games.Protocol
	TunnelPort uint16
	Dest       string
	LANName    *string `json:"lanName,omitempty"`
}

type hostedResource struct {
	server *transport.GameServer
	peers  *transport.PeerActivity
	// Failed connections to the game itself, and when the last was noticed.
	dialFailures int64
	dialFailed   time.Time
	stopping
}

type hostSnapshot struct {
	Connected  map[string]time.Time    `json:"connected"`
	Requests   []transport.JoinRequest `json:"requests,omitempty"`
	DialFailed *time.Time              `json:"dialFailed,omitempty"`
}

// snapshot reports what happened since the last one. The caller holds the owner
// lock and asks about once a second.
func (h *hostedResource) snapshot() hostSnapshot {
	out := hostSnapshot{Connected: h.peers.Snapshot(), Requests: h.server.TakeRequests()}
	if failures := h.server.Stats().DialFailures; failures != h.dialFailures {
		h.dialFailures, h.dialFailed = failures, time.Now().UTC()
	}
	if failed := h.dialFailed; !failed.IsZero() {
		out.DialFailed = &failed
	}
	return out
}

// hostLogID keeps a hosted game's log apart from a saved server's.
func hostLogID(id resourceID) resourceID { return resourceID{"host/" + id.ID, id.Generation} }

func resolveHostRelay() (any, error) {
	ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
	defer cancel()
	region, err := transport.ResolveRegion(ctx, transport.RegionSpec{})
	if err != nil {
		return nil, errors.New("could not select a Tailcat relay; check your internet connection and try again")
	}
	return region, nil
}

func startHost(id resourceID, game hostedGame, keys gamehost.Keys, approved []string) error {
	if id.ID == "" || id.Generation == 0 {
		return errors.New("invalid host resource generation")
	}
	for live := range owner.hosts {
		if live.ID == id.ID {
			return errors.New("host resource must be stopped before replacement")
		}
	}
	dest, err := netip.ParseAddrPort(game.Dest)
	if err != nil || dest.Addr() != netip.AddrFrom4([4]byte{127, 0, 0, 1}) {
		return errors.New("desktop hosting requires a 127.0.0.1 destination")
	}
	private, psk, err := keys.Parse()
	if err != nil {
		return err
	}
	peers, err := gamehost.ParseApproved(approved)
	if err != nil {
		return err
	}
	var allowTCPDial func() bool
	if game.LANName != nil {
		if game.Type != games.MinecraftJava || game.Protocol != games.TCP {
			return errors.New("desktop LAN sharing requires Minecraft Java TCP")
		}
		discovery := owner.lan
		world := lanWorld{Name: *game.LANName, Port: dest.Port()}
		allowTCPDial = func() bool { return discovery.live(world) }
	}
	address, _ := keys.Address(true) // also returned if its relay is not allowed
	logID := hostLogID(id)
	logf := verboseLog(logID, keys.PrivateKey, keys.PresharedKey, address)
	mailbox.Lock()
	mailbox.events[logID] = map[string]any{}
	mailbox.Unlock()
	activity := transport.NewPeerActivity()
	server, err := transport.StartGameServer(transport.ServerOptions{
		ID: id.ID, Game: game.Type, Protocol: game.Protocol, TunnelPort: game.TunnelPort,
		Dest: dest, Private: private, PSK: psk, Region: keys.Region, Approved: peers, Peers: activity,
		CollectRequests: true, ExpiresAt: keys.ExpiresAt, AllowTCPDial: allowTCPDial,
		Logf: logf, Event: func(kind, msg string) { logf("%s: %s", kind, msg) },
	})
	if err != nil {
		forgetLog(logID)
		return err
	}
	owner.hosts[id] = &hostedResource{server: server, peers: activity}
	return nil
}

// revokeHosted ends the access of some devices without disturbing the others.
// After an error the caller must stop the game.
func revokeHosted(id resourceID, revoked []string) error {
	keys, err := gamehost.ParseApproved(revoked)
	if err != nil {
		return err
	}
	owner.Lock()
	host := owner.hosts[id]
	if !owner.initialized || host == nil || host.closed != nil {
		owner.Unlock()
		return errors.New("host resource is unavailable")
	}
	owner.Unlock()
	return host.server.Revoke(keys)
}

// stopHost returns once every session of the game has ended. Revocation relies
// on that, and on startHost refusing a replacement until then.
func stopHost(id resourceID) (any, error) {
	owner.Lock()
	if !owner.initialized {
		owner.Unlock()
		return nil, errNotInitialized
	}
	host := owner.hosts[id]
	if host == nil {
		owner.Unlock()
		return nil, nil
	}
	finish := host.begin(host.server.Close)
	owner.Unlock()

	finish()
	owner.Lock()
	defer owner.Unlock()
	removeHost(id, host)
	return hostSnapshot{Connected: host.peers.Snapshot()}, nil
}

func removeHost(id resourceID, host *hostedResource) {
	if owner.hosts[id] == host {
		delete(owner.hosts, id)
		forgetLog(hostLogID(id))
	}
}

// stopAllHosts returns once the sessions of every game have ended. A busy game
// needs seconds for that, so they all close at once.
func stopAllHosts() (any, error) {
	owner.Lock()
	if !owner.initialized {
		owner.Unlock()
		return nil, errNotInitialized
	}
	hosts := maps.Clone(owner.hosts)
	var closing sync.WaitGroup
	for _, host := range hosts {
		closing.Go(host.begin(host.server.Close))
	}
	owner.Unlock()

	closing.Wait()
	owner.Lock()
	defer owner.Unlock()
	stopped := make(map[string]hostSnapshot, len(hosts))
	for id, host := range hosts {
		removeHost(id, host)
		stopped[id.ID] = hostSnapshot{Connected: host.peers.Snapshot()}
	}
	return stopped, nil
}
