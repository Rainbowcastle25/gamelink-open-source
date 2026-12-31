package discovery

// MessagePacket negotiates a NetherNet connection. RecipientID is the network
// identity; Data contains the signal's separate connection ID.
type MessagePacket struct {
	RecipientID uint64
	Data        string
}

func (*MessagePacket) ID() uint16 { return IDMessagePacket }
