package discovery

// ResponsePacket advertises an application's world data.
type ResponsePacket struct{ ApplicationData []byte }

func (*ResponsePacket) ID() uint16 { return IDResponsePacket }
