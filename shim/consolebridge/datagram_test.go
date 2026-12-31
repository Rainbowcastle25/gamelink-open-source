package consolebridge

import (
	"bytes"
	"testing"
	"time"
)

// fragments returns every packet of a datagram, each in its own memory.
func fragments(session, sequence uint64, data []byte) [][]byte {
	var buf [MaxPacket]byte
	var out [][]byte
	for p := range Fragment(&buf, session, sequence, data) {
		out = append(out, bytes.Clone(p))
	}
	return out
}

func TestFragmentsRoundTrip(t *testing.T) {
	for _, n := range []int{1, fragmentSize, fragmentSize + 1, MaxDatagram} {
		data := bytes.Repeat([]byte{0x87}, n)
		packets := fragments(12, 34, data)
		if len(packets) != packetCount(n) {
			t.Fatalf("%d packets for %d bytes", len(packets), n)
		}
		var r Reassembler
		for i := len(packets) - 1; i >= 0; i-- {
			if len(packets[i]) > MaxPacket {
				t.Fatal("packet too big")
			}
			id, out, err := r.Add(packets[i], time.Now())
			if err != nil || id != 12 {
				t.Fatalf("%d: %v", n, err)
			}
			if i == 0 && !bytes.Equal(out, data) {
				t.Fatal("payload mismatch")
			}
		}
	}
}
func TestFragmentRejectsMalformedAndBounded(t *testing.T) {
	if len(fragments(1, 1, make([]byte, MaxDatagram+1))) != 0 || len(fragments(1, 1, nil)) != 0 {
		t.Fatal("accepted a datagram that cannot be sent")
	}
	packets := fragments(1, 1, make([]byte, fragmentSize+1))
	var r Reassembler
	now := time.Now()
	if _, _, err := r.Add(packets[0], now); err != nil {
		t.Fatal(err)
	}
	if _, _, err := r.Add(packets[0], now); err == nil {
		t.Fatal("accepted duplicate")
	}
	packets[1][5] = 1
	if _, _, err := r.Add(packets[1], now); err == nil {
		t.Fatal("accepted reserved bits")
	}
}

// One packet lost per datagram fills the table. Media must keep flowing.
func TestFullReassemblerStillDeliversMedia(t *testing.T) {
	var r Reassembler
	now := time.Now()
	two := bytes.Repeat([]byte{0x42}, fragmentSize+1)
	first := make([][]byte, maxAssemblies+1)
	for i := range first {
		p := fragments(2, uint64(i+1), two)
		first[i] = p[1]
		if i == maxAssemblies {
			break
		}
		if _, _, err := r.Add(p[0], now.Add(time.Duration(i)*time.Millisecond)); err != nil {
			t.Fatal(err)
		}
	}
	now = now.Add(maxAssemblies * time.Millisecond)
	small := fragments(2, 1000, []byte("small"))
	if _, out, err := r.Add(small[0], now); err != nil || string(out) != "small" {
		t.Fatalf("single-packet datagram: %q %v", out, err)
	}
	if len(r.pending) != maxAssemblies {
		t.Fatal("single-packet datagram displaced an incomplete one")
	}
	p := fragments(2, 1001, two)
	if _, _, err := r.Add(p[0], now); err != nil {
		t.Fatal(err)
	}
	if len(r.pending) != maxAssemblies {
		t.Fatalf("%d incomplete datagrams kept, want %d", len(r.pending), maxAssemblies)
	}
	if _, out, err := r.Add(p[1], now); err != nil || !bytes.Equal(out, two) {
		t.Fatalf("two-packet datagram: %d bytes, %v", len(out), err)
	}
	// Only the oldest one made room: its late second half completes nothing.
	if _, out, _ := r.Add(first[0], now); out != nil {
		t.Fatal("kept the oldest datagram")
	}
	if _, out, err := r.Add(first[2], now); err != nil || !bytes.Equal(out, two) {
		t.Fatalf("lost a newer datagram: %v", err)
	}
}
