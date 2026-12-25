package integration

import (
	"context"
	"encoding/json"
	"net"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"testing"
	"time"

	"github.com/gamelink-project/gamelink/shim/games"
	"github.com/gamelink-project/gamelink/shim/transport"
	"github.com/tailscale/tailcat"
)

// The owner can see afterwards who asked to join, was let in, played and was
// removed, with the shipped agent and a real tunnel.
func TestAgentRecordsWhoAskedPlayedAndLeft(t *testing.T) {
	env := newAgentEnv(t, startRelay(t))
	env.addGame("mc", games.Custom, games.TCP, 7000, tcpEcho(t))
	addr := tailcat.Addr(env.invite("mc").Addr) // also enables join requests
	env.serve()
	friend, public := newKey()

	type entry struct {
		Time          time.Time
		Kind          string
		Game          string
		PublicKey     string
		Label         string
		PreviousLabel string
	}
	// Oldest first.
	activity := func() []entry {
		var out struct{ Activity []entry }
		if err := json.Unmarshal(env.cli("activity", "--game", "mc", "--json"), &out); err != nil {
			t.Fatal(err)
		}
		slices.Reverse(out.Activity)
		return out.Activity
	}
	waitFor := func(kinds ...string) []entry {
		t.Helper()
		var got []string
		for deadline := time.Now().Add(agentWait); time.Now().Before(deadline); time.Sleep(100 * time.Millisecond) {
			entries := activity()
			got = got[:0]
			for _, e := range entries {
				got = append(got, e.Kind)
			}
			if slices.Equal(got, kinds) {
				return entries
			}
		}
		t.Fatalf("activity is %v, want %v", got, kinds)
		return nil
	}

	opts := joinOpts(addr, games.TCP, 7000, friend)
	opts.ConnectTimeout = 3 * time.Second
	if tun, err := transport.Join(context.Background(), opts); err == nil {
		tun.Stop()
		t.Fatal("a device joined without approval")
	}
	waitFor("requested")
	env.cli("requests", "approve", public, "--label", "Sam")
	waitFor("requested", "approved")
	env.waitApproved("mc", 1)

	tun, err := transport.Join(context.Background(), desktopOpts(addr, games.TCP, 7000, friend, false))
	if err != nil {
		t.Fatal(err)
	}
	defer tun.Stop()
	// Being connected is not playing: only game traffic counts.
	time.Sleep(6 * time.Second)
	waitFor("requested", "approved")
	c, err := net.Dial("tcp", tun.Status().LocalAddr)
	if err != nil {
		t.Fatal(err)
	}
	defer c.Close()
	if err := echoOnce(c, "playing", 5*time.Second); err != nil {
		t.Fatal(err)
	}
	waitFor("requested", "approved", "connected")

	env.cli("devices", "rename", "--game", "mc", "--key", public, "--label", "Sam's PC")
	waitFor("requested", "approved", "connected", "renamed")
	if err := echoOnce(c, "still playing", 5*time.Second); err != nil {
		t.Fatalf("a rename ended the session: %v", err)
	}
	env.revoke("mc", public)
	waitFor("requested", "approved", "connected", "renamed", "revoked")
	// Nobody may ask again before the invitation is replaced.
	c.Close()
	tun.Stop()
	env.cli("invite", "rotate", "--game", "mc", "--allow-local-relay")
	entries := waitFor("requested", "approved", "connected", "renamed", "revoked", "rotated")
	for _, e := range entries[:5] {
		if e.PublicKey != public || e.Time.IsZero() {
			t.Fatalf("incomplete entry %+v", e)
		}
	}
	if e := entries[3]; e.Label != "Sam's PC" || e.PreviousLabel != "Sam" {
		t.Fatalf("rename recorded as %+v", e)
	}

	// The file outlives the agent and holds nothing that grants access.
	keys := env.keys("mc")
	env.stop()
	path := filepath.Join(env.dir, "activity.json")
	stat, err := os.Stat(path)
	if err != nil || stat.Mode().Perm() != 0o600 {
		t.Fatalf("activity.json is not private: %v %v", stat, err)
	}
	raw, err := os.ReadFile(path)
	if err != nil {
		t.Fatal(err)
	}
	for _, secret := range []string{string(addr), string(keys.Addr()), "privkey:", "glink1."} {
		if strings.Contains(string(raw), secret) {
			t.Fatal("the activity history contains a secret")
		}
	}
	if len(activity()) != len(entries) {
		t.Fatal("stopping the agent changed the history")
	}
}
