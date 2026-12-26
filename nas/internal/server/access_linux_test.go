//go:build linux

package server

import (
	"context"
	"net/http"
	"net/http/httptest"
	"testing"
)

func TestClassifySourceUnixGatewayPeer(t *testing.T) {
	r := httptest.NewRequest(http.MethodGet, "http://localhost/ws", nil)
	r.RemoteAddr = "127.0.0.1:0"
	r = r.WithContext(context.WithValue(r.Context(), peerUIDKey{}, uint32(65534)))
	if got := classifySource(r); got != SourceExternal {
		t.Fatalf("unix 网关入口应按外网处理，got %v", got)
	}
}
