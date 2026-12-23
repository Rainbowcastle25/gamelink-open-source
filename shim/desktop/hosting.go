package main

import (
	"context"
	"errors"
	"net/netip"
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
	stopping
}

type hostSnapshot struct {
	Connected map[string]time.Time    `json:"connected"`
	Requests  []transport.JoinRequest `json:"requests,omitempty"`
}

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
	activity := transport.NewPeerActivity()
	server, err := transport.StartGameServer(transport.ServerOptions{
		ID: id.ID, Game: game.Type, Protocol: game.Protocol, TunnelPort: game.TunnelPort,
		Dest: dest, Private: private, PSK: psk, Region: keys.Region, Approved: peers, Peers: activity,
		CollectRequests: true, ExpiresAt: keys.ExpiresAt, AllowTCPDial: allowTCPDial,
	})
	if err != nil {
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
	if owner.hosts[id] == host {
		delete(owner.hosts, id)
	}
	return hostSnapshot{Connected: host.peers.Snapshot()}, nil
}
