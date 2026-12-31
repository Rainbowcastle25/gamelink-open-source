// Package games names the supported game types and transport protocols. The
// catalog with their ports and instructions is in the Rust core.
package games

import "github.com/gamelink-project/gamelink/shim/rustcore"

// Protocol is the transport protocol a game uses.
type Protocol string

const (
	TCP Protocol = "tcp"
	UDP Protocol = "udp"
)

// Valid reports whether p is a supported protocol.
func (p Protocol) Valid() bool {
	var valid bool
	return rustcore.Invoke("games.valid_protocol", map[string]any{"proto": p}, &valid) == nil && valid
}

// Type identifies a kind of game.
type Type string

const (
	MinecraftJava    Type = "minecraft-java"
	MinecraftBedrock Type = "minecraft-bedrock"
	Factorio         Type = "factorio"
	Custom           Type = "custom"
)
