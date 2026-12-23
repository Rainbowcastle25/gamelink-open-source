// Package hosthttp provides bounded HTTP I/O to the Rust host applications.
// Rust owns registration, credentials at rest, and all response interpretation.
package hosthttp

import (
	"bytes"
	"context"
	"crypto/tls"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net"
	"net/http"
	"net/netip"
	"net/url"
	"strings"
	"time"
	"unicode"
)

func Do(input []byte) (any, error) {
	var args struct {
		URL            string          `json:"url"`
		Verb           string          `json:"verb"`
		Token          string          `json:"token"`
		Body           json.RawMessage `json:"body"`
		TimeoutSeconds int             `json:"timeoutSeconds"`
		MaxBytes       int64           `json:"maxBytes"`
		// Explain adds a second line to an error for the caller to show: the
		// peer's own message for a status, or the kind of connection failure.
		// The first line never changes.
		Explain bool `json:"explain"`
	}
	if json.Unmarshal(input, &args) != nil {
		return nil, errors.New("invalid HTTP transport request")
	}
	u, err := url.Parse(args.URL)
	if err != nil || u.Host == "" || u.User != nil || u.Fragment != "" || (u.Scheme != "http" && u.Scheme != "https") {
		return nil, errors.New("HTTP transport requires an HTTPS URL without credentials")
	}
	if u.Scheme == "http" {
		ip, err := netip.ParseAddr(u.Hostname())
		if err != nil || !ip.IsLoopback() {
			return nil, errors.New("unencrypted HTTP transport is limited to literal loopback addresses")
		}
	}
	if args.Verb != http.MethodGet && args.Verb != http.MethodPost {
		return nil, errors.New("unsupported HTTP transport method")
	}
	if args.TimeoutSeconds <= 0 || args.TimeoutSeconds > 95 {
		return nil, errors.New("invalid HTTP transport timeout")
	}
	if args.MaxBytes <= 0 || args.MaxBytes > 2<<20 {
		args.MaxBytes = 2 << 20
	}
	ctx, cancel := context.WithTimeout(context.Background(), time.Duration(args.TimeoutSeconds)*time.Second)
	defer cancel()
	var body io.Reader
	if len(args.Body) > 0 && string(args.Body) != "null" {
		body = bytes.NewReader(args.Body)
	}
	req, err := http.NewRequestWithContext(ctx, args.Verb, args.URL, body)
	if err != nil {
		return nil, errors.New("could not prepare HTTP transport request")
	}
	req.Header.Set("Authorization", "Bearer "+args.Token)
	req.Header.Set("Accept", "application/json")
	if body != nil {
		req.Header.Set("Content-Type", "application/json")
	}
	transport := &http.Transport{Proxy: nil, DialContext: (&net.Dialer{Timeout: 5 * time.Second}).DialContext, TLSHandshakeTimeout: 5 * time.Second}
	defer transport.CloseIdleConnections()
	client := &http.Client{Transport: transport, Timeout: time.Duration(args.TimeoutSeconds) * time.Second, CheckRedirect: func(*http.Request, []*http.Request) error { return http.ErrUseLastResponse }}
	resp, err := client.Do(req)
	if err != nil {
		return nil, explained(args.Explain, "HTTP transport request failed", failureKind(err))
	}
	defer resp.Body.Close()
	if resp.StatusCode < 200 || resp.StatusCode >= 300 {
		text := ""
		if args.Explain {
			text = peerMessage(resp.Body, args.Token)
		}
		return nil, explained(args.Explain, fmt.Sprintf("HTTP transport returned status %d", resp.StatusCode), text)
	}
	data, err := io.ReadAll(io.LimitReader(resp.Body, args.MaxBytes+1))
	if err != nil || int64(len(data)) > args.MaxBytes {
		return nil, errors.New("HTTP transport response exceeded its limit or could not be read")
	}
	var value any
	if json.Unmarshal(data, &value) != nil {
		return nil, errors.New("HTTP transport response was not valid JSON")
	}
	return value, nil
}

func explained(explain bool, message, detail string) error {
	if explain && detail != "" {
		message += "\n" + detail
	}
	return errors.New(message)
}

func failureKind(err error) string {
	var certificate *tls.CertificateVerificationError
	var record tls.RecordHeaderError
	var alert tls.AlertError
	var timeout net.Error
	switch {
	case errors.As(err, &certificate), errors.As(err, &record), errors.As(err, &alert), errors.Is(err, http.ErrSchemeMismatch):
		return "tls"
	case errors.As(err, &timeout) && timeout.Timeout():
		return "timeout"
	}
	return "unreachable"
}

const maxPeerMessage = 600

// peerMessage reads the "error" text of a GameLink agent's JSON reply. It is
// shown to the user, so it is cut short and reduced to one line of plain text.
// Replies in any other form, such as a proxy's error page, are ignored.
func peerMessage(body io.Reader, token string) string {
	data, err := io.ReadAll(io.LimitReader(body, 16<<10))
	var reply struct {
		Error string `json:"error"`
	}
	if err != nil || json.Unmarshal(data, &reply) != nil {
		return ""
	}
	if token != "" && strings.Contains(reply.Error, token) {
		return ""
	}
	text := strings.Map(func(r rune) rune {
		switch {
		case unicode.IsSpace(r), unicode.IsControl(r):
			return ' '
		case unicode.Is(unicode.Bidi_Control, r):
			return -1
		}
		return r
	}, reply.Error)
	runes := []rune(strings.TrimSpace(text))
	if len(runes) > maxPeerMessage {
		return string(runes[:maxPeerMessage]) + "…"
	}
	return string(runes)
}
