// Package identity manages persistent cryptographic identities.
//
// A GameLink device identity is a Tailcat/WireGuard node key pair. The public
// half ("nodekey:<64 hex>") is what a server owner approves; the private half
// never leaves the device and is sealed at rest (DPAPI on Windows, 0600 file
// permissions everywhere).
package identity

import (
	"time"

	"tailscale.com/types/key"
)

// Identity is a device's persistent node key.
type Identity struct {
	Private key.NodePrivate
	Created time.Time
}

// New generates a fresh identity in memory.
func New() *Identity {
	return &Identity{Private: key.NewNode(), Created: time.Now().UTC().Truncate(time.Second)}
}
