package main

import (
	"context"
	"encoding/json"
	"errors"
	"io"
	"net"
	"net/netip"
	"os"
	"slices"
	"strings"
	"sync/atomic"
	"testing"
	"time"

	"github.com/gamelink-project/gamelink/shim/gamehost"
	"github.com/gamelink-project/gamelink/shim/games"
	"github.com/gamelink-project/gamelink/shim/transport"
	"github.com/tailscale/tailcat"
	"tailscale.com/envknob"
	"tailscale.com/net/netcheck"
	"tailscale.com/syncs"
	"tailscale.com/tailcfg"
	"tailscale.com/tstest/integration"
	"tailscale.com/types/key"
	"tailscale.com/types/logger"
)

func TestMain(m *testing.M) {
	envknob.Setenv("IN_TS_TEST", "true")
	netcheck.HookStartCaptivePortalDetection.SetForTest(func(context.Context, *netcheck.Client, *tailcfg.DERPMap, tailcfg.DERPRegionID, func(bool)) (<-chan struct{}, func()) {
		return syncs.ClosedChan(), func() {}
	})
	os.Exit(m.Run())
}

func TestDesktopHostAccessAndRevocation(t *testing.T) {
	relay := integration.RunDERPAndSTUN(t, logger.Discard, "127.0.0.1").Regions[1]
	echo, err := net.Listen("tcp4", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	defer echo.Close()
	var accepted atomic.Int64
	go func() {
		for {
			c, err := echo.Accept()
			if err != nil {
				return
			}
			accepted.Add(1)
			go func() {
				defer c.Close()
				_, _ = io.Copy(c, c)
			}()
		}
	}()
	invoke := func(request map[string]any) (any, error) {
		t.Helper()
		raw, err := json.Marshal(request)
		if err != nil {
			t.Fatal(err)
		}
		return dispatch(raw)
	}
	must := func(request map[string]any) any {
		t.Helper()
		out, err := invoke(request)
		if err != nil {
			t.Fatalf("%v: %v", request["method"], err)
		}
		return out
	}
	must(map[string]any{"method": "init"})
	defer must(map[string]any{"method": "shutdown"})
	generated := must(map[string]any{"method": "host_generate"}).(map[string]string)
	keys := gamehost.Keys{PrivateKey: generated["privateKey"], PresharedKey: generated["presharedKey"], Region: relay}
	alice, bob, stranger := key.NewNode(), key.NewNode(), key.NewNode()
	start := func(generation uint64, dest string, approved ...key.NodePublic) (any, error) {
		return invoke(map[string]any{
			"method": "host_start", "id": "game", "generation": generation,
			"keys": keys, "approved": approved,
			"game": hostedGame{Type: games.MinecraftJava, Protocol: games.TCP, TunnelPort: 25565, Dest: dest},
		})
	}
	if _, err := start(1, "192.0.2.3:25565", alice.Public()); err == nil {
		t.Fatal("accepted non-loopback destination")
	}
	if _, err := start(1, echo.Addr().String()); err != nil {
		t.Fatal(err)
	}
	if _, err := start(2, echo.Addr().String(), bob.Public()); err == nil {
		t.Fatal("replacement began before stop")
	}
	addr, err := keys.Address(true) // Only the test uses a loopback DERP.
	if err != nil {
		t.Fatal("failed to build relay address")
	}
	if string(owner.hosts[resourceID{"game", 1}].server.Addr()) != addr {
		t.Fatal("invitation address differs from the running host")
	}

	join := func(device key.NodePrivate) (*transport.Tunnel, error) {
		ctx, cancel := context.WithTimeout(context.Background(), 8*time.Second)
		defer cancel()
		return transport.Join(ctx, transport.TunnelOptions{
			Identity: device, Game: games.MinecraftJava, Proto: games.TCP, TunnelPort: 25565,
			Addr: tailcat.Addr(addr), AllowLocalRelay: true, ConnectTimeout: 4 * time.Second,
			PreferPort: 25565,
		})
	}
	echoOn := func(c net.Conn) {
		t.Helper()
		c.SetDeadline(time.Now().Add(5 * time.Second))
		// A Minecraft Java login, because only logins count as play.
		payload := []byte("\x10\x00\xff\x05\x09127.0.0.1\x63\xdd\x02desktop-hosted echo")
		if _, err := c.Write(payload); err != nil {
			t.Fatal(err)
		}
		got := make([]byte, len(payload))
		if _, err := io.ReadFull(c, got); err != nil || string(got) != string(payload) {
			t.Fatalf("desktop host did not forward to the loopback game: %v", err)
		}
	}
	echoThrough := func(device key.NodePrivate) (net.Conn, *transport.Tunnel) {
		t.Helper()
		tun, err := join(device)
		if err != nil {
			t.Fatal("approved device could not join:", err)
		}
		t.Cleanup(tun.Stop)
		c, err := net.DialTimeout("tcp", tun.Status().LocalAddr, 5*time.Second)
		if err != nil {
			t.Fatal(err)
		}
		t.Cleanup(func() { c.Close() })
		echoOn(c)
		return c, tun
	}

	noResponse := func(device key.NodePrivate) {
		t.Helper()
		tun, err := join(device)
		if tun != nil {
			tun.Stop()
		}
		if !errors.Is(err, transport.ErrNoResponse) {
			t.Fatalf("unapproved invitation holder: want no response, got %v", err)
		}
	}
	snapshot := func() hostSnapshot {
		return must(map[string]any{"method": "host_peers"}).(map[string]hostSnapshot)["game"]
	}
	expectRequest := func(peers hostSnapshot, device key.NodePublic) {
		t.Helper()
		if len(peers.Requests) != 1 || peers.Requests[0].PublicKey != device ||
			peers.Requests[0].FirstSeen.IsZero() || peers.Requests[0].Attempts == 0 {
			t.Fatal("missing refusal batch for the retrying device")
		}
	}
	allow := func(generation uint64, approved ...key.NodePublic) map[string]any {
		return map[string]any{"method": "host_allow", "id": "game", "generation": generation, "approved": approved}
	}
	if _, err := invoke(allow(1, alice.Public())); err == nil {
		t.Fatal("knock-only server accepted an in-place approval")
	}
	noResponse(alice)
	knocks := snapshot()
	expectRequest(knocks, alice.Public())
	if len(knocks.Connected) != 0 || accepted.Load() != 0 {
		t.Fatal("knock-only mode reached the game port")
	}
	if len(snapshot().Requests) != 0 {
		t.Fatal("request batch was delivered twice")
	}
	must(map[string]any{"method": "host_stop", "id": "game", "generation": 1})
	if _, err := start(2, echo.Addr().String(), alice.Public()); err != nil {
		t.Fatal(err)
	}
	aliceConn, _ := echoThrough(alice)
	noResponse(stranger)
	peers := snapshot()
	expectRequest(peers, stranger.Public())
	if peers.Connected[alice.Public().String()].IsZero() || !peers.Connected[stranger.Public().String()].IsZero() {
		t.Fatal("incorrect authenticated gameplay timestamps")
	}
	if _, err := invoke(allow(1, bob.Public())); err == nil {
		t.Fatal("approved a device against a stale generation")
	}
	if _, err := invoke(allow(2, bob.Public(), key.NodePublic{})); err == nil {
		t.Fatal("accepted a batch containing an invalid key")
	}
	noResponse(bob)
	must(allow(2, bob.Public()))
	_, bobTunnel := echoThrough(bob)
	bobTunnel.Stop()
	echoOn(aliceConn)
	if snapshot().Connected[bob.Public().String()].IsZero() {
		t.Fatal("missing gameplay timestamp for the live-approved device")
	}
	must(map[string]any{"method": "host_stop", "id": "game", "generation": 2})
	aliceConn.SetReadDeadline(time.Now().Add(5 * time.Second))
	if _, err := aliceConn.Read(make([]byte, 1)); err == nil {
		t.Fatal("revoked device's old session is still open")
	} else if e, ok := err.(net.Error); ok && e.Timeout() {
		t.Fatal("revocation did not terminate the open session")
	}
	if _, err := start(3, echo.Addr().String(), bob.Public()); err != nil {
		t.Fatal(err)
	}
	must(map[string]any{"method": "host_stop", "id": "game", "generation": 2}) // stale stop
	noResponse(alice)
	_, bobTunnel = echoThrough(bob)
	bobTunnel.Stop()
	must(map[string]any{"method": "host_stop", "id": "game", "generation": 3})

	t.Run("LANExpiryRefusesDialAfterSuspendBeforePoll", func(t *testing.T) {
		discovery := owner.lan
		started := time.Now()
		var elapsed atomic.Int64
		discovery.clock = func() time.Time {
			return started.Add(time.Duration(elapsed.Load()))
		}
		world := lanWorld{Name: "Cabin", Port: netip.MustParseAddrPort(echo.Addr().String()).Port()}
		discovery.record(world)
		_, err := invoke(map[string]any{
			"method": "host_start", "id": "game", "generation": 4,
			"keys": keys, "approved": []key.NodePublic{bob.Public()},
			"game": hostedGame{Type: games.MinecraftJava, Protocol: games.TCP, TunnelPort: 25565, Dest: echo.Addr().String(), LANName: &world.Name},
		})
		if err != nil {
			t.Fatal(err)
		}
		tun, err := join(bob)
		if err != nil {
			t.Fatal(err)
		}
		defer tun.Stop()
		open := func() net.Conn {
			t.Helper()
			c, err := net.DialTimeout("tcp", tun.Status().LocalAddr, 5*time.Second)
			if err != nil {
				t.Fatal(err)
			}
			c.SetDeadline(time.Now().Add(5 * time.Second))
			return c
		}
		live := open()
		defer live.Close()
		if _, err := live.Write([]byte("a")); err != nil {
			t.Fatal(err)
		}
		var got [1]byte
		if _, err := io.ReadFull(live, got[:]); err != nil || got[0] != 'a' {
			t.Fatal("a fresh LAN announcement did not allow forwarding")
		}

		elapsed.Store(int64(lanPacketTTL))
		worlds, err := discovery.snapshot(lanPacketTTL)
		if err != nil || slices.Contains(worlds, world) || !discovery.live(world) {
			t.Fatal("a packet aged six seconds should only remain visible to the existing share")
		}

		// Simulate resuming with the last packet still cached and no LAN or
		// host reconciliation call.
		elapsed.Store(int64(lanShareTTL))
		before := accepted.Load()
		expired := open()
		defer expired.Close()
		_, _ = expired.Write([]byte("b"))
		if n, err := expired.Read(make([]byte, 1)); n != 0 || err == nil {
			t.Fatal("an inbound flow reached the expired LAN destination")
		} else if e, ok := err.(net.Error); ok && e.Timeout() {
			t.Fatal("the expired inbound flow was not refused")
		}
		if accepted.Load() != before {
			t.Fatal("the expired flow opened a connection to the game port")
		}
		worlds, err = discovery.snapshot(lanShareTTL)
		if err != nil || slices.Contains(worlds, world) {
			t.Fatal("the first poll after suspend still reported the stale world")
		}
	})
}

// Ending the sessions of a busy game takes about two seconds. The app must stay
// usable meanwhile, and quitting must not add those up for every game.
func TestStoppingBusyGames(t *testing.T) {
	relay := integration.RunDERPAndSTUN(t, logger.Discard, "127.0.0.1").Regions[1]
	echo, err := net.Listen("tcp4", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	defer echo.Close()
	go func() {
		for {
			c, err := echo.Accept()
			if err != nil {
				return
			}
			go func() { defer c.Close(); _, _ = io.Copy(c, c) }()
		}
	}()
	if _, err := request(t, "init", nil); err != nil {
		t.Fatal(err)
	}
	defer request(t, "shutdown", nil)
	player := key.NewNode()
	start := func(game string, generation int, keys gamehost.Keys) error {
		_, err := request(t, "host_start", map[string]any{
			"id": game, "generation": generation, "keys": keys, "approved": []key.NodePublic{player.Public()},
			"game": hostedGame{Type: games.Custom, Protocol: games.TCP, TunnelPort: 7000, Dest: echo.Addr().String()},
		})
		return err
	}
	names := []string{"a", "b", "c", "d", "e", "f"}
	keys := map[string]gamehost.Keys{}
	sessions := map[string]net.Conn{}
	for _, name := range names {
		out, err := request(t, "host_generate", nil)
		if err != nil {
			t.Fatal(err)
		}
		generated := out.(map[string]string)
		keys[name] = gamehost.Keys{PrivateKey: generated["privateKey"], PresharedKey: generated["presharedKey"], Region: relay}
		if err := start(name, 1, keys[name]); err != nil {
			t.Fatal(err)
		}
		addr, err := keys[name].Address(true)
		if err != nil {
			t.Fatal("failed to build relay address")
		}
		tun, err := transport.Join(context.Background(), transport.TunnelOptions{
			Identity: player, Game: games.Custom, Proto: games.TCP, TunnelPort: 7000, Addr: tailcat.Addr(addr), AllowLocalRelay: true,
		})
		if err != nil {
			t.Fatal(err)
		}
		t.Cleanup(tun.Stop)
		c, err := net.Dial("tcp", tun.Status().LocalAddr)
		if err != nil {
			t.Fatal(err)
		}
		t.Cleanup(func() { c.Close() })
		c.SetDeadline(time.Now().Add(20 * time.Second))
		if _, err := c.Write([]byte("x")); err != nil {
			t.Fatal(err)
		}
		if _, err := io.ReadFull(c, make([]byte, 1)); err != nil {
			t.Fatal(err)
		}
		sessions[name] = c
	}

	stopped := make(chan error, 1)
	go func() {
		_, err := request(t, "host_stop", map[string]any{"id": "a", "generation": 1})
		stopped <- err
	}()
	waitClosing(t, func() bool { return owner.hosts[resourceID{"a", 1}].closed != nil })
	quickStats(t)
	if err := start("a", 2, keys["a"]); err == nil {
		t.Fatal("a replacement started while the old game was closing")
	}
	select {
	case <-stopped:
		t.Fatal("this test needs a stop that is still running")
	default:
	}
	if err := <-stopped; err != nil {
		t.Fatal(err)
	}
	if _, err := sessions["a"].Read(make([]byte, 1)); err == nil {
		t.Fatal("host_stop returned while the player's session was open")
	}
	if err := start("a", 2, keys["a"]); err != nil {
		t.Fatalf("no replacement after the stop: %v", err)
	}

	started := time.Now()
	out, err := request(t, "host_stop_all", nil)
	if err != nil {
		t.Fatal(err)
	}
	if took := time.Since(started); took > 6*time.Second {
		t.Fatalf("stopping %d games took %v", len(names), took)
	}
	last := out.(map[string]hostSnapshot)
	if len(last) != len(names) || len(owner.hosts) != 0 {
		t.Fatalf("stopped %d of %d games", len(last), len(names))
	}
	for _, name := range names[1:] {
		if _, err := sessions[name].Read(make([]byte, 1)); err == nil {
			t.Fatalf("game %s still had a player after it was stopped", name)
		}
		if last[name].Connected[player.Public().String()].IsZero() {
			t.Fatalf("game %s lost its player's last connection time", name)
		}
	}
	if err := start("b", 2, keys["b"]); err != nil {
		t.Fatalf("no replacement after stopping everything: %v", err)
	}
}

// The host's own row and log must say when friends arrive but the game is down.
func TestGameThatDoesNotAnswerIsReported(t *testing.T) {
	relay := integration.RunDERPAndSTUN(t, logger.Discard, "127.0.0.1").Regions[1]
	closed, err := net.Listen("tcp4", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	closed.Close()
	must := func(method string, fields map[string]any) any {
		t.Helper()
		out, err := request(t, method, fields)
		if err != nil {
			t.Fatalf("%s: %v", method, err)
		}
		return out
	}
	must("init", nil)
	defer request(t, "shutdown", nil)
	must("verbose", map[string]any{"verbose": true})
	device := must("generate", nil).(map[string]any)
	must("identity", map[string]any{"privateKey": device["privateKey"]})
	generated := must("host_generate", nil).(map[string]string)
	keys := gamehost.Keys{PrivateKey: generated["privateKey"], PresharedKey: generated["presharedKey"], Region: relay}
	addr, err := keys.Address(true)
	if err != nil {
		t.Fatal("failed to build relay address")
	}
	must("host_start", map[string]any{
		"id": "game", "generation": 1, "keys": keys, "approved": []any{device["publicKey"]},
		"game": hostedGame{Type: games.MinecraftJava, Protocol: games.TCP, TunnelPort: 25565, Dest: closed.Addr().String()},
	})
	peers := func() hostSnapshot { return must("host_peers", nil).(map[string]hostSnapshot)["game"] }
	if peers().DialFailed != nil {
		t.Fatal("reported a failure before anyone connected")
	}
	must("check", map[string]any{
		"id": "saved", "generation": 1, "address": addr, "allowLocalRelay": true,
		"options": map[string]any{"Game": "minecraft-java", "Proto": "tcp", "TunnelPort": 25565},
	})
	var lines []string
	var result map[string]any
	for deadline := time.Now().Add(20 * time.Second); result == nil && time.Now().Before(deadline); time.Sleep(20 * time.Millisecond) {
		for _, event := range must("events", nil).([]map[string]any) {
			switch event["kind"] {
			case "log":
				lines = append(lines, event["value"].(logBuffer).Lines...)
			case "check_end":
				result = event["value"].(map[string]any)
			}
		}
	}
	if result["outcome"] != "online" || result["gameReachable"] != "no" {
		t.Fatalf("check of a stopped game: %v", result)
	}
	failed := peers().DialFailed
	if failed == nil || time.Since(*failed) > time.Minute {
		t.Fatalf("no dial failure reported: %v", failed)
	}
	if again := peers().DialFailed; again == nil || !again.Equal(*failed) {
		t.Fatal("an old failure was reported as a new one")
	}
	// The app tells an old connection's status from the current one's by this.
	must("stop", map[string]any{"id": "saved", "generation": 1})
	must("join", map[string]any{
		"id": "saved", "generation": 2, "address": addr, "allowLocalRelay": true,
		"options": map[string]any{"Game": "minecraft-java", "Proto": "tcp", "TunnelPort": 25565},
	})
	var stats struct {
		OK map[string]struct {
			State      string
			Generation uint64
		}
	}
	for deadline := time.Now().Add(20 * time.Second); stats.OK["saved"].State == "" && time.Now().Before(deadline); time.Sleep(20 * time.Millisecond) {
		if err := json.Unmarshal(response([]byte(`{"method":"stats"}`)), &stats); err != nil {
			t.Fatal(err)
		}
	}
	if got := stats.OK["saved"]; got.State != "connected" || got.Generation != 2 {
		t.Fatalf("live status: %+v", got)
	}
	text := strings.Join(lines, "\n")
	for _, want := range []string{"[saved] ", "[host/game] ", "cannot reach the game server"} {
		if !strings.Contains(text, want) {
			t.Errorf("the log has no %q", want)
		}
	}
	for _, secret := range []string{addr, keys.PrivateKey, keys.PresharedKey, device["privateKey"].(string)} {
		if strings.Contains(text, secret) {
			t.Fatal("the log contains a secret")
		}
	}
}
