package transport

import (
	"bufio"
	"bytes"
	"encoding/binary"
	"io"
	"net"
	"strings"
	"testing"
	"time"

	"github.com/gamelink-project/gamelink/shim/games"
)

func javaVarint(v int) []byte { return binary.AppendUvarint(nil, uint64(uint32(v))) }

func javaPacket(id byte, body []byte) []byte {
	return append(append(javaVarint(len(body)+1), id), body...)
}

func javaHandshake(version int, host string, next byte) []byte {
	body := append(javaVarint(version), javaVarint(len(host))...)
	body = append(append(body, host...), 0x63, 0xdd, next)
	return javaPacket(0, body)
}

func javaReply(id byte, status string) []byte {
	return javaPacket(id, append(javaVarint(len(status)), status...))
}

// fakeJava runs one connection of a server that waits for the client to speak.
func fakeJava(t *testing.T, answer func(net.Conn)) net.Conn {
	t.Helper()
	server, client := net.Pipe()
	t.Cleanup(func() { server.Close(); client.Close() })
	go func() {
		defer server.Close()
		request := make([]byte, len(javaStatusRequest(25565)))
		if _, err := io.ReadFull(server, request); err != nil {
			return
		}
		if purpose, err := javaPurpose(request); err == nil && purpose == javaStatus && bytes.HasSuffix(request, []byte{1, 0}) {
			answer(server)
		}
	}()
	return client
}

func TestJavaProbe(t *testing.T) {
	status := `{"version":{"name":"1.21","protocol":767},"favicon":"` + strings.Repeat("a", 20000) + `"}`
	for _, tc := range []struct {
		name, want string
		answer     []byte
	}{
		{"status", "yes", javaReply(0, status)},
		{"status disabled", "unknown", nil},
		{"wrong packet", "unknown", javaReply(1, status)},
		{"not a status", "unknown", javaReply(0, "hello")},
		{"other protocol", "unknown", []byte("HTTP/1.1 400 Bad Request\r\n\r\n")},
		{"length mismatch", "unknown", append(javaVarint(500), javaReply(0, "{}")[1:]...)},
	} {
		t.Run(tc.name, func(t *testing.T) {
			c := fakeJava(t, func(server net.Conn) { _, _ = server.Write(tc.answer) })
			if got := probeJava(c, 25565); got != tc.want {
				t.Fatalf("probe = %q, want %q", got, tc.want)
			}
		})
	}
}

func TestJavaNumbers(t *testing.T) {
	for _, data := range [][]byte{{}, {0x80}, {0xff, 0xff, 0xff, 0xff, 0x0f}, {0xff, 0xff, 0xff, 0xff, 0xff, 0x01}} {
		if _, _, err := readJavaVarint(bytes.NewReader(data)); err == nil {
			t.Errorf("accepted %x", data)
		}
	}
	if v, n, err := readJavaVarint(bufio.NewReader(bytes.NewReader(javaVarint(25565)))); v != 25565 || n != 3 || err != nil {
		t.Errorf("25565 decoded as %d, %d, %v", v, n, err)
	}
}

// Only bytes that show play may count as play: a login for Minecraft Java and
// any first byte for a game whose protocol GameLink does not know.
func TestPlayIsToldApartFromChecks(t *testing.T) {
	for _, tc := range []struct {
		name string
		game games.Type
		sent []byte
		want int
	}{
		{"silent check", games.Custom, nil, 0},
		{"custom game", games.Custom, []byte("hi"), 1},
		{"Java status", games.MinecraftJava, javaStatusRequest(25565), 0},
		{"Java list with a real version", games.MinecraftJava, append(javaHandshake(767, "127.0.0.1", 1), 1, 0), 0},
		{"Java login", games.MinecraftJava, append(javaHandshake(767, "127.0.0.1", 2), "login"...), 1},
		{"Java transfer", games.MinecraftJava, javaHandshake(767, "127.0.0.1", 3), 1},
		{"Java longest address", games.MinecraftJava, javaHandshake(767, strings.Repeat("é", 255), 2), 1},
		{"Java pre-1.7 list", games.MinecraftJava, []byte{0xfe, 0x01, 0xfa}, 0},
		{"Java garbage", games.MinecraftJava, bytes.Repeat([]byte{0x7f, 0x00}, 3000), 0},
		{"Java endless handshake", games.MinecraftJava, append([]byte{0xff, 0x7f, 0, 1, 0xff, 0x7f}, make([]byte, 5000)...), 0},
	} {
		t.Run(tc.name, func(t *testing.T) {
			for _, chunk := range []int{1, len(tc.sent) + 1} {
				var got bytes.Buffer
				played := 0
				c := newPlayConn(&bufferConn{Buffer: &got}, tc.game, func() { played++ })
				for rest := tc.sent; len(rest) > 0; {
					n := min(chunk, len(rest))
					if _, err := c.Write(rest[:n]); err != nil {
						t.Fatal(err)
					}
					rest = rest[n:]
				}
				if played != tc.want {
					t.Errorf("chunks of %d: played %d times, want %d", chunk, played, tc.want)
				}
				if !bytes.Equal(got.Bytes(), tc.sent) {
					t.Error("changed what the game receives")
				}
				if cap(c.first) > 2*maxJavaHandshake {
					t.Errorf("kept %d bytes of a handshake", cap(c.first))
				}
			}
		})
	}
}

type bufferConn struct {
	net.Conn
	*bytes.Buffer
}

func (c *bufferConn) Read(p []byte) (int, error)  { return c.Buffer.Read(p) }
func (c *bufferConn) Write(p []byte) (int, error) { return c.Buffer.Write(p) }

func TestGameProbePacing(t *testing.T) {
	tcp := &Tunnel{opts: TunnelOptions{Proto: games.TCP, HealthInterval: 5 * time.Second}}
	for _, tc := range []struct {
		name            string
		last            string
		inUse, wasInUse bool
		since           time.Duration
		want            bool
	}{
		{"idle and answered", "yes", false, false, 55 * time.Second, false},
		{"idle for a minute", "yes", false, false, time.Minute, true},
		{"idle with an unknown answer", "unknown", false, false, 55 * time.Second, false},
		{"playing", "yes", true, true, time.Hour, false},
		{"stopped game", "no", false, false, 0, true},
		{"stopped game with a stale session", "no", true, true, 0, true},
		{"session just ended", "yes", false, true, 5 * time.Second, true},
	} {
		if got := tcp.probeDue(tc.last, tc.inUse, tc.wasInUse, tc.since); got != tc.want {
			t.Errorf("%s: probe = %v", tc.name, got)
		}
	}
	tcp.dialFails.Store(1)
	if !tcp.probeDue("yes", true, true, 0) {
		t.Error("a failed connection did not cause a probe")
	}
	bedrock := &Tunnel{opts: TunnelOptions{Game: games.MinecraftBedrock, Proto: games.UDP, HealthInterval: 5 * time.Second}}
	if bedrock.probeDue("yes", true, true, 55*time.Second) || !bedrock.probeDue("yes", true, true, time.Minute) {
		t.Error("Bedrock should be asked once a minute, also while a media stream is open")
	}
	factorio := &Tunnel{opts: TunnelOptions{Game: games.Factorio, Proto: games.UDP, HealthInterval: 5 * time.Second}}
	if !factorio.probeDue("yes", true, true, 0) {
		t.Error("Factorio's ping reuses one flow and should run on every check")
	}
}
