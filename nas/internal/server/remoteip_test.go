package server

import (
	"net/http"
	"testing"
)

func TestForwardedIP(t *testing.T) {
	cases := []struct {
		name string
		xff  string
		xri  string
		want string
	}{
		{"none", "", "", ""},
		{"xff single", "192.168.1.108", "", "192.168.1.108"},
		{"xff chain takes rightmost valid", "bad, 10.0.0.5, 172.16.0.1", "", "172.16.0.1"},
		{"spoofed xff prefix ignored", "1.2.3.4, 192.168.1.108", "", "192.168.1.108"},
		{"xff ipv6", "fe80::1", "", "fe80::1"},
		{"fallback xri", "", "192.168.1.120", "192.168.1.120"},
		{"xff invalid falls to xri", "not-an-ip", "192.168.1.120", "192.168.1.120"},
		{"all invalid", "bad", "also-bad", ""},
	}
	for _, c := range cases {
		r := &http.Request{Header: http.Header{}}
		if c.xff != "" {
			r.Header.Set("X-Forwarded-For", c.xff)
		}
		if c.xri != "" {
			r.Header.Set("X-Real-IP", c.xri)
		}
		if got := forwardedIP(r); got != c.want {
			t.Errorf("%s: forwardedIP = %q, want %q", c.name, got, c.want)
		}
	}
}
