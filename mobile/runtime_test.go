package mobile

import (
	"encoding/json"
	"net"
	"net/netip"
	"strings"
	"testing"
	"time"

	"github.com/gamelink-project/gamelink/shim/games"
	"github.com/gamelink-project/gamelink/shim/invite"
	"github.com/tailscale/tailcat"
	"tailscale.com/tailcfg"
	"tailscale.com/types/key"
)

func mobileTestInvitation(t *testing.T, bridge int) string {
	t.Helper()
	ci := tailcat.ConnInfo{
		ServerPublic: tailcat.NodePublic{NodePublic: key.NewNode().Public()},
		PresharedKey: tailcat.NewPresharedKey(),
		RegionID:     tailcfg.DERPRegionID(1),
		Region:       []*tailcfg.DERPRegion{{RegionID: 1, Nodes: []*tailcfg.DERPNode{{HostName: "127.0.0.1", InsecureForTests: true, DERPPort: 3340}}}},
	}
	text, err := invite.Encode(invite.Invite{V: 1, Name: "test", Game: games.MinecraftBedrock, Proto: games.UDP, Port: 19132, Addr: string(ci.Addr()), ConsoleBridge: bridge}, invite.Options{AllowLocalRelay: true})
	if err != nil {
		t.Fatal(err)
	}
	return text
}

func loopbackInterfaceIndex(t *testing.T) int {
	t.Helper()
	i, err := net.InterfaceByName("lo")
	if err != nil {
		t.Skip("loopback interface is unavailable")
	}
	return i.Index
}

func TestStartRequiresPrivateLANAndExplicitLoopbackOptIn(t *testing.T) {
	identity, err := GenerateIdentity()
	if err != nil {
		t.Fatal(err)
	}
	defer clear(identity)
	invitation := mobileTestInvitation(t, 1)
	for _, ip := range []string{"8.8.8.8", "169.254.1.2"} {
		b, _ := json.Marshal(runtimeConfig{Invitation: invitation, LANIPv4: ip, AllowLocalRelay: true})
		if r, err := Start(string(b), identity); err == nil {
			r.Stop()
			t.Fatalf("accepted invalid LAN selection %s", ip)
		}
	}
	if validMobileLAN(netip.MustParseAddr("127.0.0.2"), false) {
		t.Fatal("accepted loopback for production console discovery")
	}
}

func TestStartUnsupportedBridgeAndCancellableReconnect(t *testing.T) {
	idx := loopbackInterfaceIndex(t)
	identity, err := GenerateIdentity()
	if err != nil {
		t.Fatal(err)
	}
	base := runtimeConfig{LANIPv4: "127.0.0.2", LANPrefix: 8, InterfaceIndex: idx, AllowLocalRelay: true}
	base.Invitation = mobileTestInvitation(t, 0)
	b, _ := json.Marshal(base)
	if _, err := Start(string(b), identity); err == nil || err.Error() != "unsupported_bridge" {
		t.Fatalf("unsupported invitation error = %v", err)
	}

	base.Invitation = mobileTestInvitation(t, 1)
	b, _ = json.Marshal(base)
	// Stop immediately after Start to cover a cancellation while the dial worker
	// may not have reached a stable state yet.
	pending, err := Start(string(b), identity)
	if err != nil {
		t.Fatal(err)
	}
	pending.Stop()
	var stopped runtimeStatus
	if err := json.Unmarshal([]byte(pending.Status()), &stopped); err != nil || stopped.State != "stopped" {
		t.Fatalf("pending stop status: %+v %v", stopped, err)
	}

	started := time.Now()
	r, err := Start(string(b), identity)
	if err != nil {
		t.Fatal(err)
	}
	if time.Since(started) > time.Second {
		t.Fatal("Start waited for network connection instead of returning promptly")
	}
	deadline := time.Now().Add(3 * time.Second)
	observedUnreachable := false
	for time.Now().Before(deadline) {
		var s runtimeStatus
		_ = json.Unmarshal([]byte(r.Status()), &s)
		if s.State == "unreachable" {
			observedUnreachable = true
			if strings.Contains(r.Status(), string(identity)) || strings.Contains(r.Status(), base.Invitation) || s.Path != "unknown" {
				t.Fatalf("runtime status leaked data or path: %+v", s)
			}
			break
		}
		time.Sleep(10 * time.Millisecond)
	}
	if !observedUnreachable {
		t.Fatalf("runtime did not report unreachable: %s", r.Status())
	}
	stopAt := time.Now()
	r.Stop()
	if time.Since(stopAt) > 5*time.Second {
		t.Fatal("stop took too long")
	}
	var got runtimeStatus
	if err := json.Unmarshal([]byte(r.Status()), &got); err != nil || got.State != "stopped" {
		t.Fatalf("stopped status: %+v %v", got, err)
	}
	r.Stop()
}

func TestRetryDelayStartsOverAfterWorkingSession(t *testing.T) {
	var delay time.Duration
	for _, want := range []time.Duration{1, 2, 4, 8, 16, 30, 30} {
		if delay = retryDelay(delay, false, time.Hour); delay != want*time.Second {
			t.Fatalf("delay %v, want %v", delay, want*time.Second)
		}
	}
	if delay = retryDelay(delay, true, time.Second); delay != 30*time.Second {
		t.Fatalf("waits %v after a session that ended right away", delay)
	}
	if delay = retryDelay(delay, true, time.Minute); delay != time.Second {
		t.Fatalf("waits %v after a session that worked", delay)
	}
}

func TestPrivateLANValidation(t *testing.T) {
	for _, tc := range []struct {
		ip   string
		loop bool
		want bool
	}{{"192.168.1.4", false, true}, {"10.0.0.2", false, true}, {"127.0.0.2", false, false}, {"127.0.0.2", true, true}, {"8.8.8.8", true, false}, {"169.254.0.1", true, false}} {
		got := validMobileLAN(netip.MustParseAddr(tc.ip), tc.loop)
		if got != tc.want {
			t.Errorf("validMobileLAN(%s,%t) = %t, want %t", tc.ip, tc.loop, got, tc.want)
		}
	}
}

func TestPhoneRequiresOrdinaryBedrockAndStopsPendingJoin(t *testing.T) {
	identity, err := GenerateIdentity()
	if err != nil {
		t.Fatal(err)
	}
	defer clear(identity)
	cfg := runtimeConfig{Phone: true, Invitation: mobileTestInvitation(t, 1), AllowLocalRelay: true}
	start := func() (*Runtime, error) {
		b, _ := json.Marshal(cfg)
		return Start(string(b), identity)
	}
	if r, err := start(); err == nil {
		r.Stop()
		t.Fatal("accepted bridge invitation for phone")
	}
	cfg.Invitation = mobileTestInvitation(t, 0)
	ordinary, _, err := invite.Parse(cfg.Invitation, invite.Options{AllowLocalRelay: true})
	if err != nil {
		t.Fatal(err)
	}
	other := ordinary
	other.Game = games.Factorio
	wrongGame, err := invite.Encode(other, invite.Options{AllowLocalRelay: true})
	if err != nil {
		t.Fatal(err)
	}
	b, _ := json.Marshal(runtimeConfig{Phone: true, Invitation: wrongGame, AllowLocalRelay: true})
	if r, err := Start(string(b), identity); err == nil {
		r.Stop()
		t.Fatal("phone mode accepted a non-Bedrock UDP invitation")
	}
	cfg.AllowLocalRelay = false
	if r, err := start(); err == nil {
		r.Stop()
		t.Fatal("production phone accepted a private relay")
	}
	cfg.AllowLocalRelay = true
	r, err := start()
	if err != nil {
		t.Fatal(err)
	}
	r.Stop()
	r.Stop()
	if strings.Contains(r.Status(), cfg.Invitation) || strings.Contains(r.Status(), string(identity)) {
		t.Fatal("phone status leaked credentials")
	}
	var s runtimeStatus
	if json.Unmarshal([]byte(r.Status()), &s) != nil || s.State != "stopped" || s.LocalPort != 0 {
		t.Fatal("phone did not stop cleanly")
	}
}
