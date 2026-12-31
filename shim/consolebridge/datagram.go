// Package consolebridge contains the bounded wire protocol for the console relay.
package consolebridge

import (
	"encoding/binary"
	"errors"
	"iter"
	"sync"
	"time"
)

const (
	MaxPacket        = 1232
	MaxDatagram      = 65507 // maximum IPv4 UDP payload
	headerSize       = 24
	fragmentSize     = MaxPacket - headerSize
	maxAssemblies    = 64
	assemblyLifetime = time.Second // later fragments of live media are useless
)

var ErrInvalidFragment = errors.New("invalid console bridge datagram fragment")

// packetCount returns how many Tailcat packets carry size bytes.
func packetCount(size int) int { return (size + fragmentSize - 1) / fragmentSize }

// Fragment divides a datagram into bounded Tailcat packets, or none if it
// cannot be sent. Each packet is built in buf and valid until the next one.
// IDs must be unique within a session for at least the reassembly lifetime.
func Fragment(buf *[MaxPacket]byte, session, sequence uint64, data []byte) iter.Seq[[]byte] {
	return func(yield func([]byte) bool) {
		if session == 0 || sequence == 0 || len(data) == 0 || len(data) > MaxDatagram {
			return
		}
		copy(buf[:2], "GB")
		buf[2] = 1
		buf[4] = byte(packetCount(len(data)))
		buf[5] = 0
		binary.BigEndian.PutUint16(buf[6:8], uint16(len(data)))
		binary.BigEndian.PutUint64(buf[8:16], session)
		binary.BigEndian.PutUint64(buf[16:24], sequence)
		for i := byte(0); len(data) > 0; i++ {
			buf[3] = i
			n := copy(buf[headerSize:], data)
			data = data[n:]
			if !yield(buf[:headerSize+n]) {
				return
			}
		}
	}
}

type assemblyKey struct{ session, sequence uint64 }
type assembly struct {
	created               time.Time
	size, count, received int
	parts                 [][]byte
}

// Reassembler bounds memory and lifetime. Use a separate instance per
// authenticated peer and direction, and discard it when the peer disconnects.
type Reassembler struct {
	mu      sync.Mutex
	pending map[assemblyKey]*assembly
}

// Expire releases incomplete datagrams even when no further traffic arrives.
func (r *Reassembler) Expire(now time.Time) {
	r.mu.Lock()
	defer r.mu.Unlock()
	for k, a := range r.pending {
		if now.Before(a.created) || now.Sub(a.created) >= assemblyLifetime {
			delete(r.pending, k)
		}
	}
}

// DropSession releases all buffered fragments at a session's stop boundary.
func (r *Reassembler) DropSession(session uint64) {
	r.mu.Lock()
	defer r.mu.Unlock()
	for k := range r.pending {
		if k.session == session {
			delete(r.pending, k)
		}
	}
}

// Add accepts one packet. A nil payload with no error means more fragments
// are needed. Malformed or conflicting fragments are rejected. A datagram that
// fits in one packet is returned as part of p, without a copy. When too many
// are incomplete, the oldest makes room.
func (r *Reassembler) Add(p []byte, now time.Time) (uint64, []byte, error) {
	if len(p) < headerSize || len(p) > MaxPacket || string(p[:2]) != "GB" || p[2] != 1 || p[5] != 0 {
		return 0, nil, ErrInvalidFragment
	}
	idx, count, size := int(p[3]), int(p[4]), int(binary.BigEndian.Uint16(p[6:8]))
	session, seq := binary.BigEndian.Uint64(p[8:16]), binary.BigEndian.Uint64(p[16:24])
	if session == 0 || seq == 0 || size == 0 || size > MaxDatagram || count != packetCount(size) || idx >= count {
		return 0, nil, ErrInvalidFragment
	}
	want := fragmentSize
	if idx == count-1 {
		want = size - idx*fragmentSize
	}
	if len(p)-headerSize != want {
		return 0, nil, ErrInvalidFragment
	}
	if count == 1 {
		return session, p[headerSize:], nil
	}
	r.mu.Lock()
	defer r.mu.Unlock()
	if r.pending == nil {
		r.pending = make(map[assemblyKey]*assembly)
	}
	for k, a := range r.pending {
		if now.Sub(a.created) >= assemblyLifetime || now.Before(a.created) {
			delete(r.pending, k)
		}
	}
	k := assemblyKey{session, seq}
	a := r.pending[k]
	if a == nil {
		if len(r.pending) >= maxAssemblies {
			r.dropOldest()
		}
		a = &assembly{created: now, size: size, count: count, parts: make([][]byte, count)}
		r.pending[k] = a
	}
	if a.size != size || a.count != count || a.parts[idx] != nil {
		delete(r.pending, k)
		return 0, nil, ErrInvalidFragment
	}
	a.parts[idx] = append([]byte(nil), p[headerSize:]...)
	a.received++
	if a.received != count {
		return session, nil, nil
	}
	out := make([]byte, 0, size)
	for _, part := range a.parts {
		out = append(out, part...)
	}
	delete(r.pending, k)
	return session, out, nil
}

// dropOldest is called with the lock held.
func (r *Reassembler) dropOldest() {
	var oldest assemblyKey
	var created time.Time
	for k, a := range r.pending {
		if created.IsZero() || a.created.Before(created) {
			oldest, created = k, a.created
		}
	}
	delete(r.pending, oldest)
}
