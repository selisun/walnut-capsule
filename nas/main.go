package main

import (
	"crypto/sha256"
	"crypto/tls"
	"encoding/hex"
	"encoding/json"
	"flag"
	"fmt"
	"io"
	"log"
	"net"
	"net/http"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"time"

	"hetao-nas/internal/metrics"
	"hetao-nas/internal/server"
)

const appName = "hetaocapsule"

// defaultPort 是安装向导里的默认 listening 端口，也是老版本（无 port 文件）的回落值。
// 18765：原 8765 在 fnOS 上会与 nas-ai-downloader 冲突，启动脚本也会在占用时自动改用空闲端口。
const defaultPort = 18765

// appVersion 仅作 TRIM_APPVER 缺失时的兜底显示，正常由 fpk 注入。
// 需与 hetaocapsule/manifest 的 version 保持一致。
const appVersion = "0.3.33"

// clientVersion 电脑端安装器版本，需与 capsule/installer/hetao-capsule.iss 的 AppVer 一致。
// 版本策略：客户端与 fpk 各自独立计数——客户端每改一次递增；fpk 有改动也递增。
const clientVersion = "0.3.59"

func main() {
	flagAddr := flag.String("addr", "", "监听地址（默认取安装时填写的端口，缺失回落 :18765）")
	flag.Parse()

	// fnOS 运行期注入的路径：TRIM_PKGVAR 持久化目录、TRIM_APPDEST 安装目录。
	// 非 fpk 环境（本地调试）为空，此时仅跑 TCP API。
	stateDir := os.Getenv("TRIM_PKGVAR")
	appDest := os.Getenv("TRIM_APPDEST")

	listenAddr, listenPort := resolveListenAddr(*flagAddr, stateDir)

	// 配对令牌：CAPSULE_TOKEN 指定则用之（启动脚本从 var/token 注入，保证重启不变）；
	// 未指定则生成并落盘到 TRIM_PKGVAR/token。令牌保证非空：server 对无令牌请求一律拒绝。
	var tokenFile string
	if stateDir != "" {
		tokenFile = filepath.Join(stateDir, "token")
	}
	tok := server.NewTokenStore(os.Getenv("CAPSULE_TOKEN"), tokenFile)
	tok.Ensure()
	log.Printf("配对令牌已就绪：%s（完整值请在本应用管理页点「显示」查看/复制）", server.MaskToken(tok.Get()))

	col := metrics.NewCollector(stateDir)

	// 网卡选择：状态目录里若存有 iface 且未用 NET_IFACE 环境变量强制指定，则应用之。
	if stateDir != "" && os.Getenv("NET_IFACE") == "" {
		if b, err := os.ReadFile(filepath.Join(stateDir, "iface")); err == nil {
			if name := strings.TrimSpace(string(b)); name != "" {
				col.SetNetIface(name)
			}
		}
	}

	// 手动协商速率：WiFi 网卡不导出 sysfs speed，管理页填写的值存于状态目录，启动时恢复。
	if stateDir != "" {
		if b, err := os.ReadFile(filepath.Join(stateDir, "netspeed")); err == nil {
			// 边界检查：正常应 <100 字节，限 4KB 防御异常写入
			if len(b) > 4096 {
				log.Printf("netspeed 文件过大 (%d 字节)，跳过", len(b))
			} else {
				var m map[string]int
				if err := json.Unmarshal(b, &m); err == nil {
					for name, mbps := range m {
						col.SetNetSpeed(name, mbps)
					}
				} else {
					log.Printf("解析 netspeed 失败：%v", err)
				}
			}
		}
	}

	col.Run()

	// 局域网 TCP：仅数据 API（/health、/metrics、/ws、/screen/config），令牌鉴权。
	// appDest 为空（非 FPK 运行）时不提供小屏控制，接口返回 503。
	screenDeps := server.ScreenDeps{}
	if appDest != "" {
		screenDeps = server.ScreenDeps{
			BinaryPath: filepath.Join(appDest, "hetao-screen-nas"),
			ConfigPath: filepath.Join(appDest, "screen", "config.toml"),
			ThemeDir:   filepath.Join(appDest, "screen", "themes"),
			StateDir:   stateDir,
		}
	}
	srv := server.New(col, tok, screenDeps)
	// 允许外网连接：默认关闭，持久化到状态目录，管理与数据服务共享同一开关。
	access := server.NewAccessPolicy(stateDir)
	srv.SetAccessPolicy(access)
	// 禁用名单落在状态目录：管理员禁用某台电脑后，重启 NAS 应用仍然生效。
	srv.Clients().SetStateDir(stateDir)
	// 飞牛统一网关 unix socket：NAS 端管理页（令牌/网卡/客户端/日志）。网关已校验飞牛登录态。
	// 放在独立监听上，局域网 TCP 端口绝不暴露该页面，令牌不会在局域网裸奔。
	if appDest != "" {
		if err := serveAdmin(appDest, stateDir, col, tok, listenPort, srv.Clients(), access, srv.Handler()); err != nil {
			log.Printf("admin socket 启动失败：%v", err)
		}
	}
	httpSrv := &http.Server{
		Addr:              listenAddr,
		Handler:           srv.Handler(),
		ReadHeaderTimeout: 5 * time.Second,
		// 只约束 keep-alive 的空闲连接；WebSocket 握手后连接被接管，不受此限
		IdleTimeout: 120 * time.Second,
	}
	ln, err := net.Listen("tcp", listenAddr)
	if err != nil {
		log.Fatalf("listen %s: %v", listenAddr, err)
	}
	var serveLn net.Listener = ln
	if cert, err := server.EnsureSelfSignedCert(stateDir); err != nil {
		log.Printf("自签证书加载失败，仅提供明文直连：%v", err)
	} else {
		serveLn = server.SniffTLSListener(ln, &tls.Config{
			Certificates: []tls.Certificate{cert},
			MinVersion:   tls.VersionTLS12,
		})
	}
	log.Printf("hetao-nas listening on %s (https/wss + legacy ws)", listenAddr)
	log.Fatal(httpSrv.Serve(serveLn))
}

// resolveListenAddr 决定局域网监听地址与端口。
// 优先级：-addr 显式指定 > CAPSULE_PORT > TRIM_SERVICE_PORT（非默认值时，平台改端口会注入）
// > 安装时写入的 ${TRIM_PKGVAR}/port > TRIM_SERVICE_PORT > 默认 18765。
func resolveListenAddr(flagAddr, stateDir string) (string, int) {
	log.Printf("环境 TRIM_SERVICE_PORT=%q", os.Getenv("TRIM_SERVICE_PORT"))
	if v := strings.TrimSpace(flagAddr); v != "" {
		if addr, port, err := parseListenAddr(v); err == nil {
			log.Printf("监听端口来源：-addr（%d）", port)
			return addr, port
		}
		log.Printf("-addr 不是有效端口：%q，已忽略", v)
	}
	if v := strings.TrimSpace(os.Getenv("CAPSULE_PORT")); v != "" {
		if addr, port, err := parseListenAddr(v); err == nil {
			log.Printf("监听端口来源：CAPSULE_PORT（%d）", port)
			return addr, port
		}
		log.Printf("CAPSULE_PORT 不是有效端口：%q，已忽略", v)
	}
	envAddr, envPort, envErr := parseListenAddr(os.Getenv("TRIM_SERVICE_PORT"))
	envUsable := envErr == nil
	// 平台端口与默认值不同，说明用户在应用中心改过端口，优先于安装时落盘的配置。
	if envUsable && envPort != defaultPort {
		log.Printf("监听端口来源：TRIM_SERVICE_PORT（%d）", envPort)
		return envAddr, envPort
	}
	if stateDir != "" {
		portFile := filepath.Join(stateDir, "port")
		if b, err := os.ReadFile(portFile); err == nil {
			raw := strings.TrimSpace(string(b))
			if addr, port, err := parseListenAddr(raw); err == nil {
				log.Printf("监听端口来源：安装配置 %s（%d）", portFile, port)
				return addr, port
			}
			log.Printf("安装配置的端口无效：%q，回落到默认 %d", raw, defaultPort)
		}
	}
	if envUsable {
		log.Printf("监听端口来源：TRIM_SERVICE_PORT 默认值（%d）", envPort)
		return envAddr, envPort
	}
	log.Printf("监听端口来源：内置默认值（%d）", defaultPort)
	return fmt.Sprintf(":%d", defaultPort), defaultPort
}

// parseListenAddr 接受纯端口（"8765"）或 host:port（":8765"、"0.0.0.0:8765"），
// 返回可直接给 http.Server 的监听地址与实际端口。
func parseListenAddr(v string) (string, int, error) {
	v = strings.TrimSpace(strings.TrimPrefix(v, "\ufeff"))
	if n, err := strconv.Atoi(v); err == nil {
		if n < 1 || n > 65535 {
			return "", 0, fmt.Errorf("port out of range: %d", n)
		}
		return ":" + strconv.Itoa(n), n, nil
	}
	_, portStr, err := net.SplitHostPort(v)
	if err != nil {
		return "", 0, err
	}
	n, err := strconv.Atoi(portStr)
	if err != nil || n < 1 || n > 65535 {
		return "", 0, fmt.Errorf("invalid port %q", portStr)
	}
	return v, n, nil
}

// serveAdmin 在 ${TRIM_APPDEST}/app.sock 上提供管理页，
// 网关把 /app/<appname>/* 转发到这里（保留前缀，由 handler 剥离）。
func serveAdmin(appDest, stateDir string, col *metrics.Collector, tok *server.TokenStore, servicePort int, clients *server.ClientRegistry, access *server.AccessPolicy, dataHandler http.Handler) error {
	sock := filepath.Join(appDest, "app.sock")
	_ = os.Remove(sock) // 清理上次遗留
	ln, err := net.Listen("unix", sock)
	if err != nil {
		return err
	}
	// 网关 worker（nobody）需要连接该 socket，因此权限位放开；
	// 真正的访问控制由 peercred.go 的对端 UID 白名单负责（未配置时只允许 root/nobody）。
	_ = os.Chmod(sock, 0o666)

	logPath := ""
	if stateDir != "" {
		logPath = filepath.Join(stateDir, "hetao-nas.log")
	}
	// 电脑端安装器随 fpk 下发到 target/ui/download/，管理页据此提供下载；
	// 启动时算一次大小与 SHA256，供页面展示核对。
	setupDir := filepath.Join(appDest, "ui", "download")
	setupVer := clientVersion
	setupPath := filepath.Join(setupDir, "hetao-capsule-setup-"+clientVersion+".exe")
	if _, err := os.Stat(setupPath); err != nil {
		// 版本号未对齐时回退到目录里最新的安装器，避免管理页下载按钮 404。
		// 页面展示的版本也改用实际文件名，避免“显示 0.2.28、实际给 0.1.60”。
		if entries, derr := os.ReadDir(setupDir); derr == nil {
			var newest string
			var newestMod time.Time
			for _, e := range entries {
				name := e.Name()
				if !strings.HasPrefix(name, "hetao-capsule-setup-") || !strings.HasSuffix(name, ".exe") {
					continue
				}
				info, ierr := e.Info()
				if ierr != nil {
					continue
				}
				if newest == "" || info.ModTime().After(newestMod) {
					newest, newestMod = name, info.ModTime()
				}
			}
			if newest != "" {
				setupPath = filepath.Join(setupDir, newest)
				setupVer = strings.TrimSuffix(strings.TrimPrefix(newest, "hetao-capsule-setup-"), ".exe")
				log.Printf("安装器版本不匹配：期望 %s，回退使用 %s", clientVersion, newest)
			}
		}
	}
	var setupSize int64
	var setupSHA string
	if st, err := os.Stat(setupPath); err == nil {
		setupSize = st.Size()
		if f, err := os.Open(setupPath); err == nil {
			hh := sha256.New()
			if _, err := io.Copy(hh, f); err == nil {
				setupSHA = hex.EncodeToString(hh.Sum(nil))
			}
			_ = f.Close()
		}
	} else {
		log.Printf("电脑端安装器未找到：%s", setupPath)
	}
	h := server.NewAdmin("/app/"+appName, server.AdminDeps{
		Col:           col,
		Tok:           tok,
		Clients:       clients,
		Access:        access,
		Version:       getenvOr("TRIM_APPVER", appVersion),
		Hostname:      col.Hostname(),
		LogPath:       logPath,
		StateDir:      stateDir,
		ServicePort:   servicePort,
		IconPath:      filepath.Join(appDest, "ui", "images", "icon_64.png"),
		SetupPath:     setupPath,
		ClientVersion: setupVer,
		ClientSize:    setupSize,
		ClientSHA256:  setupSHA,
		Start:         time.Now(),
	})
	// 同一网关前缀下同时挂数据接口（/ws、/metrics、/health、/screen/config）：
	// 电脑端经 /app/<appname>/ws 连接时仍需配对令牌，网关本身再校验一次飞牛登录态。
	prefix := "/app/" + appName
	gatewayData := http.StripPrefix(prefix, dataHandler)
	root := http.NewServeMux()
	for _, p := range []string{"/ws", "/ws-ticket", "/metrics", "/health", "/screen/config"} {
		root.Handle(prefix+p, gatewayData)
	}
	root.Handle("/", h)

	go func() {
		// 本机 unix socket 上的管理页：加超时，避免慢请求长期占住连接
		s := &http.Server{
			Handler:           root,
			ReadHeaderTimeout: 5 * time.Second,
			ReadTimeout:       15 * time.Second,
			WriteTimeout:      120 * time.Second, // 安装包约 4MB，慢速局域网也要传完
			IdleTimeout:       60 * time.Second,
			// 记录 unix socket 对端 UID：用于观察网关 worker 身份并收紧管理接口。
			ConnContext: server.ConnContext,
		}
		if err := s.Serve(ln); err != nil {
			log.Printf("admin socket serve: %v", err)
		}
	}()
	log.Printf("admin UI on unix:%s（网关路径 /app/%s）", sock, appName)
	return nil
}

func getenvOr(k, d string) string {
	if v := os.Getenv(k); v != "" {
		return v
	}
	return d
}
