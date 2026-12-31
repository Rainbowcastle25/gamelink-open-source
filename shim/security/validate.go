package security

import (
	"github.com/gamelink-project/gamelink/shim/rustcore"
	"net/netip"
)

func ValidateHostname(h string) error {
	return rustcore.Invoke("security.hostname", map[string]any{"text": h}, nil)
}
func IsPublicIP(ip netip.Addr) bool {
	var public bool
	return rustcore.Invoke("security.public_ip", map[string]any{"text": ip.String()}, &public) == nil && public
}
