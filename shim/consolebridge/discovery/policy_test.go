package discovery

import "testing"

func TestRustAdvertisementAndSignalPreserveBytes(t *testing.T) {
	ad := testServerData("raw\xff", "world\x00\xfe")
	ad.Nonce = "\xffnonce"
	wire, err := ad.MarshalBinary()
	if err != nil {
		t.Fatal(err)
	}
	var got ServerData
	if err := got.UnmarshalBinary(wire); err != nil || got != *ad {
		t.Fatalf("advertisement bytes changed: %v", err)
	}
	message := &MessagePacket{RecipientID: ^uint64(0), Data: "CONNECTREQUEST 1 raw\x00\xff"}
	pk, id, err := Unmarshal(Marshal(message, ^uint64(0)))
	if err != nil || id != ^uint64(0) {
		t.Fatal(err)
	}
	if got, ok := pk.(*MessagePacket); !ok || *got != *message {
		t.Fatal("message bytes changed")
	}
}
func TestRustDiscoveryFailClosed(t *testing.T) {
	wire := Marshal(&RequestPacket{}, 1)
	for _, index := range []int{0, 31, 32, len(wire) - 1} {
		bad := append([]byte(nil), wire...)
		bad[index] ^= 1
		if _, _, err := Unmarshal(bad); err == nil {
			t.Fatal("accepted corrupt discovery packet")
		}
	}
}
