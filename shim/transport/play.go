package transport

import (
	"bytes"
	"errors"
	"io"
	"net"
	"sync"

	"github.com/gamelink-project/gamelink/shim/games"
)

// playConn watches what a player sends to the game and calls played once, when
// it shows that the player is playing. Health checks and server lists connect
// too, and must not count as play. It wraps the game's side of a session,
// because tailcat.ProxyConns needs the tunnel's side unwrapped.
type playConn struct {
	net.Conn
	java   bool
	first  []byte // the start of a Java session, until its purpose is known
	played func() // nil once decided
	copied chan struct{}
	once   sync.Once
}

func newPlayConn(c net.Conn, game games.Type, played func()) *playConn {
	return &playConn{Conn: c, java: game == games.MinecraftJava, played: played, copied: make(chan struct{})}
}

func (c *playConn) Write(p []byte) (int, error) {
	if c.played != nil && len(p) > 0 {
		c.observe(p)
	}
	return c.Conn.Write(p)
}

func (c *playConn) observe(p []byte) {
	if c.java {
		c.first = append(c.first, p[:min(len(p), maxJavaHandshake-len(c.first))]...)
		purpose, err := javaPurpose(c.first)
		if errors.Is(err, io.EOF) && len(c.first) < maxJavaHandshake {
			return // the handshake continues in the next write
		}
		if err != nil || (purpose != javaLogin && purpose != javaTransfer) {
			c.played, c.first = nil, nil
			return
		}
	}
	played := c.played
	c.played, c.first = nil, nil
	played()
}

// Close is called by tailcat.ProxyConns once nothing more can pass in either
// direction.
func (c *playConn) Close() error {
	c.once.Do(func() { close(c.copied) })
	return c.Conn.Close()
}

func (c *playConn) CloseWrite() error {
	if cw, ok := c.Conn.(interface{ CloseWrite() error }); ok {
		return cw.CloseWrite()
	}
	return c.Conn.Close()
}

// javaPurpose returns what the handshake at the start of data asks for, or
// io.EOF if data ends too early to tell.
func javaPurpose(data []byte) (int, error) {
	r := bytes.NewReader(data)
	if _, _, err := readJavaVarint(r); err != nil {
		return 0, err
	}
	if id, _, err := readJavaVarint(r); err != nil {
		return 0, err
	} else if id != 0 {
		return 0, errJavaVarint
	}
	// The protocol version. Asking with -1 is allowed, so its value is ignored.
	if _, _, err := readJavaVarint(r); err != nil && !errors.Is(err, errJavaVarint) {
		return 0, err
	}
	host, _, err := readJavaVarint(r)
	if err != nil {
		return 0, err
	}
	const portLen = 2
	if host+portLen >= r.Len() {
		return 0, io.EOF
	}
	_, _ = r.Seek(int64(host+portLen), io.SeekCurrent)
	purpose, _, err := readJavaVarint(r)
	return purpose, err
}
