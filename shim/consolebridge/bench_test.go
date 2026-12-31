package consolebridge

import (
	"fmt"
	"testing"
	"time"
)

// 200 bytes fits in one packet, 1,228 needs two.
var benchmarkSizes = []int{200, 1228}

func BenchmarkFragment(b *testing.B) {
	for _, size := range benchmarkSizes {
		b.Run(fmt.Sprint(size), func(b *testing.B) {
			data := make([]byte, size)
			var buf [MaxPacket]byte
			b.ReportAllocs()
			for seq := uint64(1); b.Loop(); seq++ {
				for p := range Fragment(&buf, 1, seq, data) {
					_ = p
				}
			}
		})
	}
}

func BenchmarkAdd(b *testing.B) {
	for _, size := range benchmarkSizes {
		b.Run(fmt.Sprint(size), func(b *testing.B) {
			packets := fragments(1, 1, make([]byte, size))
			var r Reassembler
			now := time.Now()
			b.ReportAllocs()
			for b.Loop() {
				var out []byte
				for _, p := range packets {
					_, out, _ = r.Add(p, now)
				}
				if len(out) != size {
					b.Fatal("incomplete datagram")
				}
			}
		})
	}
}
