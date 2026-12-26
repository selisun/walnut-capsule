package server

import (
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"

	"hetao-nas/internal/metrics"
)

func TestClassifySource(t *testing.T) {
	cases := []struct {
		name   string
		remote string
		host   string
		hdr    map[string]string
		want   SourceKind
	}{
		{"lan private", "192.168.1.20:5000", "192.168.1.10:18765", nil, SourceLAN},
		{"lan loopback", "127.0.0.1:5000", "127.0.0.1:18765", nil, SourceLAN},
		{"lan ipv6 ula", "[fd00::2]:5000", "[fd00::1]:18765", nil, SourceLAN},
		{"lan link local", "[fe80::2]:5000", "localhost:18765", nil, SourceLAN},
		{"public ip", "8.8.8.8:5000", "192.168.1.10:18765", nil, SourceExternal},
		{"unknown peer", "bad-addr", "192.168.1.10:18765", nil, SourceExternal},
		{"forwarded header on lan", "192.168.1.20:5000", "192.168.1.10:18765", map[string]string{"X-Forwarded-For": "1.2.3.4"}, SourceExternal},
		{"real ip header on lan", "192.168.1.20:5000", "192.168.1.10:18765", map[string]string{"X-Real-IP": "1.2.3.4"}, SourceExternal},
		{"remote gateway host on lan", "192.168.1.20:5000", "demo.5ddd.com", nil, SourceExternal},
		{"remote gateway subdomain", "127.0.0.1:5000", "abc.fnnas.net", nil, SourceExternal},
	}
	for _, c := range cases {
		r := httptest.NewRequest(http.MethodGet, "http://example/health", nil)
		r.RemoteAddr = c.remote
		r.Host = c.host
		for k, v := range c.hdr {
			r.Header.Set(k, v)
		}
		if got := classifySource(r); got != c.want {
			t.Errorf("%s: got %v, want %v", c.name, got, c.want)
		}
	}
}

func TestAccessPolicyDefaultAndPersistence(t *testing.T) {
	dir := t.TempDir()
	p := NewAccessPolicy(dir)
	if p.AllowExternal() {
		t.Fatal("默认应关闭外网连接")
	}
	if err := p.SetAllowExternal(true); err != nil {
		t.Fatalf("save: %v", err)
	}
	if !NewAccessPolicy(dir).AllowExternal() {
		t.Fatal("开启状态应跨重启保留")
	}
	if err := p.SetAllowExternal(false); err != nil {
		t.Fatalf("save: %v", err)
	}
	if NewAccessPolicy(dir).AllowExternal() {
		t.Fatal("关闭状态应跨重启保留")
	}
}

func TestAccessGuardLANAndExternal(t *testing.T) {
	col := metrics.NewCollector("")
	col.Run()
	tok := NewTokenStore("secret-token", "")
	srv := New(col, tok, ScreenDeps{})
	policy := NewAccessPolicy("")
	srv.SetAccessPolicy(policy)
	h := srv.Handler()

	do := func(remote, host string) int {
		r := httptest.NewRequest(http.MethodGet, "http://x/health?token=secret-token", nil)
		r.RemoteAddr = remote
		r.Host = host
		w := httptest.NewRecorder()
		h.ServeHTTP(w, r)
		return w.Code
	}

	if code := do("192.168.1.5:5000", "192.168.1.10:18765"); code != http.StatusOK {
		t.Fatalf("关闭外网时局域网应放行，got %d", code)
	}
	if code := do("8.8.8.8:5000", "192.168.1.10:18765"); code != http.StatusForbidden {
		t.Fatalf("关闭外网时公网来源应拒绝，got %d", code)
	}
	if code := do("192.168.1.5:5000", "demo.5ddd.com"); code != http.StatusForbidden {
		t.Fatalf("关闭外网时远程网关 Host 应拒绝，got %d", code)
	}
	if code := do("127.0.0.1:5000", "localhost"); code != http.StatusOK {
		t.Fatalf("关闭外网时本机直连应放行，got %d", code)
	}
	if err := policy.SetAllowExternal(true); err != nil {
		t.Fatal(err)
	}
	if code := do("8.8.8.8:5000", "192.168.1.10:18765"); code != http.StatusOK {
		t.Fatalf("开启外网时公网来源应放行，got %d", code)
	}

	// 外网开启也必须校验配对令牌，不能绕过。
	r := httptest.NewRequest(http.MethodGet, "http://x/health?token=wrong", nil)
	r.RemoteAddr = "8.8.8.8:5000"
	w := httptest.NewRecorder()
	h.ServeHTTP(w, r)
	if w.Code != http.StatusUnauthorized {
		t.Fatalf("外网错误令牌应 401，got %d", w.Code)
	}
}

func TestAdminExternalAPI(t *testing.T) {
	dir := t.TempDir()
	policy := NewAccessPolicy(dir)
	h := NewAdmin("/app/hetaocapsule", AdminDeps{Tok: NewTokenStore("t", ""), Access: policy})

	do := func(method, body string) *httptest.ResponseRecorder {
		r := httptest.NewRequest(method, "http://x/app/hetaocapsule/api/external", strings.NewReader(body))
		r.Header.Set("X-Trim-Isadmin", "true")
		if method != http.MethodGet {
			r.Header.Set("X-Capsule-Csrf", "1")
			r.Header.Set("Content-Type", "application/json")
		}
		w := httptest.NewRecorder()
		h.ServeHTTP(w, r)
		return w
	}
	w := do(http.MethodPost, `{"allow_external":true}`)
	if w.Code != http.StatusOK || !policy.AllowExternal() || !NewAccessPolicy(dir).AllowExternal() {
		t.Fatalf("POST 开启失败: code=%d body=%s", w.Code, w.Body.String())
	}
	w = do(http.MethodGet, "")
	if w.Code != http.StatusOK || !strings.Contains(w.Body.String(), `"allow_external":true`) {
		t.Fatalf("GET 读取失败: code=%d body=%s", w.Code, w.Body.String())
	}
	w = do(http.MethodPost, `{"allow_external":false}`)
	if w.Code != http.StatusOK || policy.AllowExternal() {
		t.Fatalf("POST 关闭失败: code=%d body=%s", w.Code, w.Body.String())
	}
}

func TestAdminRequiresCsrfAndSingleAdminHeader(t *testing.T) {
	policy := NewAccessPolicy(t.TempDir())
	h := NewAdmin("/app/hetaocapsule", AdminDeps{Tok: NewTokenStore("t", ""), Access: policy})
	send := func(setup func(*http.Request)) int {
		r := httptest.NewRequest(http.MethodPost, "https://fn.example/app/hetaocapsule/api/external", strings.NewReader(`{"allow_external":true}`))
		r.Host = "fn.example"
		r.Header.Set("X-Trim-Isadmin", "true")
		r.Header.Set("Content-Type", "application/json")
		r.Header.Set("X-Capsule-Csrf", "1")
		if setup != nil {
			setup(r)
		}
		w := httptest.NewRecorder()
		h.ServeHTTP(w, r)
		return w.Code
	}
	if code := send(nil); code != http.StatusOK {
		t.Fatalf("正常同源请求应通过，got %d", code)
	}
	if code := send(func(r *http.Request) { r.Header.Del("X-Capsule-Csrf") }); code != http.StatusForbidden {
		t.Fatalf("缺少 CSRF 头应 403，got %d", code)
	}
	if code := send(func(r *http.Request) { r.Header.Set("Content-Type", "text/plain") }); code != http.StatusForbidden {
		t.Fatalf("非 JSON 写请求应 403，got %d", code)
	}
	if code := send(func(r *http.Request) { r.Header.Set("Sec-Fetch-Site", "cross-site") }); code != http.StatusForbidden {
		t.Fatalf("跨站 Sec-Fetch-Site 应 403，got %d", code)
	}
	if code := send(func(r *http.Request) { r.Header.Add("X-Trim-Isadmin", "true") }); code != http.StatusForbidden {
		t.Fatalf("重复管理员头应 403，got %d", code)
	}
}
