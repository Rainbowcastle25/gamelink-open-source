package discovery

import (
	"errors"

	"github.com/gamelink-project/gamelink/shim/rustcore"
)

// Packet is a typed LAN discovery control packet, encoded by the Rust core.
type Packet interface{ ID() uint16 }

const (
	IDRequestPacket uint16 = iota
	IDResponsePacket
	IDMessagePacket
)

type packetWire struct {
	ID        uint16 `json:"id"`
	Sender    uint64 `json:"sender"`
	Recipient uint64 `json:"recipient,omitempty"`
	Data      []byte `json:"data,omitempty"`
}

func packetValue(pk Packet) (packetWire, bool) {
	var v packetWire
	switch p := pk.(type) {
	case *RequestPacket:
		if p == nil {
			return v, false
		}
		v.ID = IDRequestPacket
	case *ResponsePacket:
		if p == nil {
			return v, false
		}
		v.ID = IDResponsePacket
		v.Data = p.ApplicationData
	case *MessagePacket:
		if p == nil {
			return v, false
		}
		v.ID = IDMessagePacket
		v.Recipient = p.RecipientID
		v.Data = []byte(p.Data)
	default:
		return v, false
	}
	return v, true
}

// Marshal encodes and seals one control packet. Invalid or oversized host
// values return nil because this upstream-compatible API has no error result.
func Marshal(pk Packet, senderID uint64) []byte {
	v, ok := packetValue(pk)
	if !ok {
		return nil
	}
	v.Sender = senderID
	// Explicit empty byte values must cross as base64, not null or absent.
	var out struct {
		Data []byte `json:"data"`
	}
	if invokePacket("discovery.packet_encode", v, &out) != nil {
		return nil
	}
	return out.Data
}
func invokePacket(method string, v packetWire, out any) error {
	// Empty data and zero recipients are valid payload values.
	return rustcore.Invoke(method, struct {
		ID        uint16 `json:"id"`
		Sender    uint64 `json:"sender"`
		Recipient uint64 `json:"recipient"`
		Data      []byte `json:"data"`
	}{v.ID, v.Sender, v.Recipient, nonNil(v.Data)}, out)
}
func nonNil(b []byte) []byte {
	if b == nil {
		return []byte{}
	}
	return b
}

// Unmarshal verifies the wire checksum and decodes one bounded packet.
// The LAN key is shared: callers must still validate and pin its UDP source.
func Unmarshal(b []byte) (Packet, uint64, error) {
	var v packetWire
	if err := rustcore.Invoke("discovery.packet_decode", struct {
		Data []byte `json:"data"`
	}{nonNil(b)}, &v); err != nil {
		return nil, 0, err
	}
	switch v.ID {
	case IDRequestPacket:
		return &RequestPacket{}, v.Sender, nil
	case IDResponsePacket:
		return &ResponsePacket{ApplicationData: v.Data}, v.Sender, nil
	case IDMessagePacket:
		return &MessagePacket{RecipientID: v.Recipient, Data: string(v.Data)}, v.Sender, nil
	}
	return nil, v.Sender, errors.New("unknown discovery packet")
}
