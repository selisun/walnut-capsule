package server

import (
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
)

func TestHandleRemoteCookieWhitelist(t *testing.T) {
	a := &admin{}
	r := httptest.NewRequest(http.MethodGet, "http://x/app/hetaocapsule/api/remote", nil)
	r.Header.Add("Cookie", "ost=ost-value-123; osrt=osrt-value-456; fnos-token=fnos-value-789; other=secret-value")
	w := httptest.NewRecorder()
	a.handleRemote(w, r)
	if w.Code != http.StatusOK {
		t.Fatalf("status=%d", w.Code)
	}
	var out struct {
		Cookie string `json:"cookie"`
	}
	if err := json.Unmarshal(w.Body.Bytes(), &out); err != nil {
		t.Fatalf("json: %v", err)
	}
	for _, want := range []string{"ost=ost-value-123", "osrt=osrt-value-456", "fnos-token=fnos-value-789"} {
		if !strings.Contains(out.Cookie, want) {
			t.Fatalf("cookie missing %q: %q", want, out.Cookie)
		}
	}
	if strings.Contains(out.Cookie, "other") || strings.Contains(out.Cookie, "secret-value") {
		t.Fatalf("non-whitelisted cookie leaked: %q", out.Cookie)
	}
}
