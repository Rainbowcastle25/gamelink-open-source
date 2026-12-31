package integration

import (
	"context"
	"encoding/binary"
	"fmt"
	"io"
	"net"
	"net/http"
	"net/netip"
	"strings"
	"sync/atomic"
	"testing"
	"time"

	"tailscale.com/types/key"

	"github.com/gamelink-project/gamelink/shim/games"
	"github.com/gamelink-project/gamelink/shim/transport"
)

// javaServer answers status requests as Minecraft Java does, and says nothing
// until the client speaks. A login gets one echo byte back.
func javaServer(t *testing.T) (netip.AddrPort, *atomic.Int64) {
	t.Helper()
	ln, err := net.Listen("tcp4", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { ln.Close() })
	var accepted atomic.Int64
	go func() {
		for {
			c, err := ln.Accept()
			if err != nil {
				return
			}
			accepted.Add(1)
			go func() {
				defer c.Close()
				var size [1]byte
				if _, err := io.ReadFull(c, size[:]); err != nil {
					return
				}
				handshake := make([]byte, size[0])
				if _, err := io.ReadFull(c, handshake); err != nil {
					return
				}
				if handshake[len(handshake)-1] == 1 {
					status := `{"description":"test"}`
					c.Write(append([]byte{byte(len(status) + 2), 0, byte(len(status))}, status...))
				}
				io.Copy(c, c)
			}()
		}
	}()
	return ln.Addr().(*net.TCPAddr).AddrPort(), &accepted
}

func javaHello(next byte) []byte {
	packet := append([]byte{0, 0xff, 0x05, 9}, "127.0.0.1"...)
	packet = append(binary.BigEndian.AppendUint16(packet, 25565), next)
	return append([]byte{byte(len(packet))}, packet...)
}

// "Last connected" tells the host who has been playing. A device that is only
// checking, or has the app open, must not appear there.
func TestJavaCheckIsOnlineAndNotPlay(t *testing.T) {
	dest, accepted := javaServer(t)
	identity := key.NewNode()
	host, peers := startGame(t, startRelay(t), games.MinecraftJava, games.TCP, 25565, dest, identity.Public())
	opts := desktopOpts(host.Addr(), games.TCP, 25565, identity, true)
	opts.Game = games.MinecraftJava
	ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
	defer cancel()
	if _, _, reachable, err := transport.CheckEndpoint(ctx, opts); err != nil || reachable != "yes" {
		t.Fatalf("check of a running server = %q, %v", reachable, err)
	}
	tun, err := transport.Join(ctx, opts)
	if err != nil {
		t.Fatal(err)
	}
	defer tun.Stop()
	if st := tun.Status(); st.GameReachable != "yes" || st.Message != "Connected" {
		t.Fatalf("joined a running server: game=%q message=%q", st.GameReachable, st.Message)
	}
	open := func(hello []byte) net.Conn {
		t.Helper()
		c, err := net.Dial("tcp", tun.Status().LocalAddr)
		if err != nil {
			t.Fatal(err)
		}
		t.Cleanup(func() { c.Close() })
		c.SetDeadline(time.Now().Add(5 * time.Second))
		if _, err := c.Write(hello); err != nil {
			t.Fatal(err)
		}
		return c
	}
	list := open(javaHello(1))
	if _, err := io.ReadFull(list, make([]byte, 10)); err != nil {
		t.Fatal(err)
	}
	if accepted.Load() < 3 || len(peers.Snapshot()) != 0 {
		t.Fatalf("%d checks counted as play for %d devices", accepted.Load(), len(peers.Snapshot()))
	}
	player := open(append(javaHello(2), 'x'))
	if _, err := io.ReadFull(player, make([]byte, 1)); err != nil {
		t.Fatal(err)
	}
	if peers.Snapshot()[identity.Public().String()].IsZero() {
		t.Fatal("a login did not count as play")
	}

	// A stopped server is still reported as such, not as unknown.
	down, _ := startGame(t, startRelay(t), games.MinecraftJava, games.TCP, 25565, deadDest(t), identity.Public())
	opts.Addr = down.Addr()
	if _, _, reachable, err := transport.CheckEndpoint(ctx, opts); err != nil || reachable != "no" {
		t.Fatalf("check of a stopped server = %q, %v", reachable, err)
	}
}

func TestCustomGameCheckIsNotPlay(t *testing.T) {
	identity := key.NewNode()
	host, peers := startGame(t, startRelay(t), games.Custom, games.TCP, 7000, tcpEcho(t), identity.Public())
	opts := desktopOpts(host.Addr(), games.TCP, 7000, identity, true)
	ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
	defer cancel()
	if _, _, _, err := transport.CheckEndpoint(ctx, opts); err != nil {
		t.Fatal(err)
	}
	tun, err := transport.Join(ctx, opts)
	if err != nil {
		t.Fatal(err)
	}
	defer tun.Stop()
	if host.Stats().Accepted < 2 || len(peers.Snapshot()) != 0 {
		t.Fatal("a silent check counted as play")
	}
	if got := roundTripTCP(t, tun.Status().LocalAddr, "x"); got != "x" {
		t.Fatal("echo failed")
	}
	if peers.Snapshot()[identity.Public().String()].IsZero() {
		t.Fatal("the player's first byte did not count as play")
	}
}

func TestBedrockCheckIsNotPlay(t *testing.T) {
	dest, _ := syntheticBedrock(t)
	identity := key.NewNode()
	host, peers := startGame(t, startRelay(t), games.MinecraftBedrock, games.UDP, 19132, dest, identity.Public())
	opts := desktopOpts(host.Addr(), games.UDP, 19132, identity, true)
	opts.Game = games.MinecraftBedrock
	ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
	defer cancel()
	if _, _, reachable, err := transport.CheckEndpoint(ctx, opts); err != nil || reachable != "yes" {
		t.Fatalf("check = %q, %v", reachable, err)
	}
	if len(peers.Snapshot()) != 0 {
		t.Fatal("a capability check counted as play")
	}
	tun, err := transport.Join(ctx, opts)
	if err != nil {
		t.Fatal(err)
	}
	defer tun.Stop()
	postOffer(t, tun.Status().LocalAddr)
	if peers.Snapshot()[identity.Public().String()].IsZero() {
		t.Fatal("an offer did not count as play")
	}
}

// postOffer sends a join offer as a Bedrock client does.
func postOffer(t *testing.T, addr string) {
	t.Helper()
	player, err := net.ListenUDP("udp4", &net.UDPAddr{IP: net.IPv4(127, 0, 0, 1)})
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { player.Close() })
	offer := fmt.Sprintf("v=0\r\na=candidate:a 1 UDP 1 127.0.0.1 %d typ host\r\n", player.LocalAddr().(*net.UDPAddr).Port)
	resp, err := http.Post("http://"+addr+"/v1/join/opaque-id", "application/sdp", strings.NewReader(offer))
	if err != nil {
		t.Fatal(err)
	}
	resp.Body.Close()
	if resp.StatusCode != http.StatusOK {
		t.Fatalf("offer returned %d", resp.StatusCode)
	}
}

// A player's own session proves that the game is up. Asking again would open a
// new connection to the game every few seconds for as long as they play.
func TestNoGameProbesWhilePlaying(t *testing.T) {
	dest, accepted := javaServer(t)
	identity := key.NewNode()
	host, _ := startGame(t, startRelay(t), games.MinecraftJava, games.TCP, 25565, dest, identity.Public())
	opts := desktopOpts(host.Addr(), games.TCP, 25565, identity, true)
	opts.Game, opts.HealthInterval = games.MinecraftJava, 200*time.Millisecond
	tun, err := transport.Join(context.Background(), opts)
	if err != nil {
		t.Fatal(err)
	}
	defer tun.Stop()
	c, err := net.Dial("tcp", tun.Status().LocalAddr)
	if err != nil {
		t.Fatal(err)
	}
	defer c.Close()
	if err := echoOnceAfter(c, javaHello(2), "play"); err != nil {
		t.Fatal(err)
	}
	time.Sleep(opts.HealthInterval)
	before := accepted.Load()
	time.Sleep(20 * opts.HealthInterval)
	if n := accepted.Load() - before; n != 0 {
		t.Fatalf("%d probes reached the game during play", n)
	}
	if err := echoOnce(c, "still playing", 5*time.Second); err != nil {
		t.Fatal(err)
	}
	// Leaving the game brings the checks back.
	c.Close()
	for deadline := time.Now().Add(5 * time.Second); accepted.Load() == before; time.Sleep(20 * time.Millisecond) {
		if time.Now().After(deadline) {
			t.Fatal("no probe after the session ended")
		}
	}
}

func echoOnceAfter(c net.Conn, hello []byte, msg string) error {
	if _, err := c.Write(hello); err != nil {
		return err
	}
	return echoOnce(c, msg, 5*time.Second)
}
