package discovery

import (
	"net/netip"
	"testing"
)

func BenchmarkReceive(b *testing.B) {
	l, err := Listen(netip.MustParseAddrPort("127.0.0.1:0"), netip.AddrPort{})
	if err != nil {
		b.Fatal(err)
	}
	defer l.Close()
	from, err := Listen(netip.MustParseAddrPort("127.0.0.1:0"), netip.AddrPort{})
	if err != nil {
		b.Fatal(err)
	}
	defer from.Close()
	b.ReportAllocs()
	for b.Loop() {
		if err := from.Send(&RequestPacket{}, l.LocalAddr()); err != nil {
			b.Fatal(err)
		}
		if _, err := l.Receive(); err != nil {
			b.Fatal(err)
		}
	}
}
