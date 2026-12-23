package transport

import (
	"bufio"
	"encoding/binary"
	"errors"
	"io"
	"net"
	"time"
)

// Minecraft Java opens every connection with a handshake packet that says what
// the client wants: a status answer for its server list, or to play.
// https://minecraft.wiki/w/Java_Edition_protocol/Packets#Handshake
const (
	javaStatus   = 1
	javaLogin    = 2
	javaTransfer = 3

	javaReplyTimeout = 4 * time.Second
	maxJavaHandshake = 2048    // the address in it is at most 255 characters
	maxJavaStatus    = 1 << 18 // a status answer is at most 32767 characters
)

// probeJava asks a Minecraft Java server for its status, as the game's own
// server list does. It must run after probeGame, which tells a stopped game
// from one that waits for the client to speak first.
func probeJava(c net.Conn, port uint16) string {
	_ = c.SetDeadline(time.Now().Add(javaReplyTimeout))
	if _, err := c.Write(javaStatusRequest(port)); err != nil {
		return "unknown"
	}
	if !isJavaStatusReply(bufio.NewReader(c)) {
		// Servers with enable-status=false hang up without answering.
		return "unknown"
	}
	return "yes"
}

func javaStatusRequest(port uint16) []byte {
	const host = "127.0.0.1"                                                 // what a player's game sends through GameLink
	handshake := []byte{0x00, 0xff, 0xff, 0xff, 0xff, 0x0f, byte(len(host))} // version -1: only asking
	handshake = append(handshake, host...)
	handshake = binary.BigEndian.AppendUint16(handshake, port)
	handshake = append(handshake, javaStatus)
	request := append([]byte{byte(len(handshake))}, handshake...)
	return append(request, 0x01, 0x00)
}

// isJavaStatusReply checks the frame around the status document: a packet with
// ID 0 that holds exactly one string, which starts a JSON object.
func isJavaStatusReply(r *bufio.Reader) bool {
	size, _, err := readJavaVarint(r)
	if err != nil || size > maxJavaStatus {
		return false
	}
	id, idLen, err := readJavaVarint(r)
	if err != nil || id != 0 {
		return false
	}
	text, textLen, err := readJavaVarint(r)
	if err != nil || text < 2 || idLen+textLen+text != size {
		return false
	}
	first, err := r.ReadByte()
	return err == nil && first == '{'
}

var errJavaVarint = errors.New("invalid Minecraft number")

// readJavaVarint returns a non-negative number and its encoded length.
func readJavaVarint(r io.ByteReader) (value, length int, err error) {
	var v uint32
	for i := range 5 {
		b, err := r.ReadByte()
		if err != nil {
			return 0, 0, err
		}
		v |= uint32(b&0x7f) << (7 * i)
		if b&0x80 == 0 {
			if int32(v) < 0 {
				return 0, 0, errJavaVarint
			}
			return int(v), i + 1, nil
		}
	}
	return 0, 0, errJavaVarint
}
