package main

import (
	"fmt"
	"strings"
	"sync/atomic"
	"time"

	"github.com/gamelink-project/gamelink/shim/security"
	"tailscale.com/types/logger"
)

const (
	maxLogLines = 200       // per connection, check or hosted game between two reads
	maxLogLine  = 2 << 10   // bytes
	maxLogBytes = 512 << 10 // together, so that a response always fits its limit
	logTime     = "15:04:05.000"
)

// verbose turns on the network log of everything at once, including what is
// already connected or hosted.
var verbose atomic.Bool

type logBuffer struct {
	Lines   []string `json:"lines"`
	Dropped int      `json:"dropped"`
}

// verboseLog returns a log function for one connection, check or hosted game.
// Every line passes the redactor, which also knows the secrets given here.
func verboseLog(id resourceID, secrets ...string) logger.Logf {
	red := security.NewRedactor(secrets...)
	return func(format string, args ...any) {
		if verbose.Load() {
			logLine(id, red.Redact(fmt.Sprintf(format, args...)))
		}
	}
}

func logLine(id resourceID, line string) {
	line = strings.TrimSpace(line)
	if len(line) > maxLogLine {
		line = strings.ToValidUTF8(line[:maxLogLine], "") + "…"
	}
	line = fmt.Sprintf("%s [%s] %s", time.Now().Format(logTime), id.ID, line)
	mailbox.Lock()
	defer mailbox.Unlock()
	slot := mailbox.events[id]
	if slot == nil {
		return
	}
	buffer, _ := slot["log"].(*logBuffer)
	if buffer == nil {
		buffer = &logBuffer{}
		slot["log"] = buffer
	}
	if len(buffer.Lines) >= maxLogLines || mailbox.logBytes+len(line) > maxLogBytes {
		buffer.Dropped++
		return
	}
	mailbox.logBytes += len(line)
	buffer.Lines = append(buffer.Lines, line)
}

func forgetLog(id resourceID) {
	mailbox.Lock()
	defer mailbox.Unlock()
	delete(mailbox.events, id)
}
