package hosthttp

import (
	"encoding/json"
	"fmt"
	"io"
	"log"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
)

func TestHTTPTransportBoundsAndRedirects(t *testing.T) {
	hits := 0
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		hits++
		if r.URL.Path == "/redirect" {
			http.Redirect(w, r, "/secret", 302)
			return
		}
		if r.URL.Path == "/error" {
			w.WriteHeader(403)
			w.Write([]byte("fixture-secret"))
			return
		}
		if r.URL.Path == "/large" {
			w.Write([]byte(strings.Repeat(" ", 100)))
			return
		}
		if r.Header.Get("Authorization") != "Bearer fixture-secret" {
			t.Error("missing credential")
		}
		w.Write([]byte(`{"state":"running"}`))
	}))
	defer server.Close()
	request := func(path string, limit int) (any, error) {
		data, _ := json.Marshal(map[string]any{"url": server.URL + path, "verb": "GET", "token": "fixture-secret", "timeoutSeconds": 1, "maxBytes": limit})
		return Do(data)
	}
	if _, err := request("/", 1024); err != nil {
		t.Fatal(err)
	}
	for _, path := range []string{"/redirect", "/error", "/large"} {
		if _, err := request(path, 32); err == nil || strings.Contains(err.Error(), "fixture-secret") {
			t.Fatalf("unsafe result %s: %v", path, err)
		}
	}
	if hits != 4 {
		t.Fatalf("redirect followed: %d requests", hits)
	}
	if _, err := Do([]byte(`{"url":"http://example.com","verb":"GET","timeoutSeconds":1}`)); err == nil {
		t.Fatal("non-loopback HTTP accepted")
	}
}

func TestExplainedErrorsKeepTheFirstLineAndBoundTheRest(t *testing.T) {
	const token = "fixture-secret"
	reason := "Panel said \"no\". Check `wings.yml`. " + strings.Repeat("ü", 460)
	refresh := "Refresh failed: " + reason + ". Previous registrations were kept."
	body, _ := json.Marshal(map[string]string{"error": refresh})
	replies := map[string]struct {
		status int
		body   string
		want   string
	}{
		"/refresh":  {502, string(body), refresh},
		"/older":    {502, `{"error":"Refresh failed; check host settings."}`, "Refresh failed; check host settings."},
		"/lines":    {400, `{"error":" one\n\u001b[31mtwo\u202e\u0000 "}`, "one  [31mtwo"},
		"/long":     {500, `{"error":"` + strings.Repeat("é", 5000) + `"}`, strings.Repeat("é", 600) + "…"},
		"/huge":     {500, `{"error":"` + strings.Repeat("x", 20<<10) + `"}`, ""},
		"/proxy":    {502, "<html>Bad gateway</html>", ""},
		"/number":   {500, `{"error":5}`, ""},
		"/no-error": {404, `{}`, ""},
		"/echo":     {403, `{"error":"bad token ` + token + `"}`, ""},
	}
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.WriteHeader(replies[r.URL.Path].status)
		w.Write([]byte(replies[r.URL.Path].body))
	}))
	defer server.Close()
	request := func(url string, explain bool) string {
		data, _ := json.Marshal(map[string]any{"url": url, "verb": "POST", "token": token, "timeoutSeconds": 1, "explain": explain})
		_, err := Do(data)
		if err == nil {
			t.Fatalf("%s succeeded", url)
		}
		return err.Error()
	}
	for path, reply := range replies {
		status := fmt.Sprintf("HTTP transport returned status %d", reply.status)
		if got := request(server.URL+path, false); got != status {
			t.Errorf("%s: %q", path, got)
		}
		want := status
		if reply.want != "" {
			want += "\n" + reply.want
		}
		if got := request(server.URL+path, true); got != want {
			t.Errorf("%s: %q, want %q", path, got, want)
		}
	}

	secure := httptest.NewTLSServer(http.NotFoundHandler())
	defer secure.Close()
	secure.Config.ErrorLog = log.New(io.Discard, "", 0)
	slow, stop := httptest.NewUnstartedServer(nil), make(chan struct{})
	slow.Config.Handler = http.HandlerFunc(func(http.ResponseWriter, *http.Request) { <-stop })
	slow.Start()
	defer slow.Close()
	defer close(stop)
	closed := httptest.NewServer(nil)
	closed.Close()
	for url, kind := range map[string]string{
		secure.URL: "tls",
		strings.Replace(server.URL, "http:", "https:", 1): "tls",
		slow.URL:   "timeout",
		closed.URL: "unreachable",
	} {
		if got := request(url, false); got != "HTTP transport request failed" {
			t.Errorf("%s: %q", kind, got)
		}
		if got := request(url, true); got != "HTTP transport request failed\n"+kind {
			t.Errorf("%s: %q", kind, got)
		}
	}
}
