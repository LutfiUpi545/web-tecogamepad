package main

import (
	"encoding/json"
	"flag"
	"fmt"
	"io/fs"
	"net"
	"net/http"
	"os"
	"os/exec"
	"os/signal"
	"runtime"
	"sort"
	"strings"
	"sync"
	"syscall"
	"time"

	webtecogamepad "web-tecogamepad"
)

const maxPlayers = 8

type LANAddr struct {
	Name    string `json:"name"`
	Address string `json:"address"`
}

type PlayerRecord struct {
	Slot          int               `json:"slot"`
	ID            string            `json:"id"`
	InputSource   string            `json:"inputSource"`
	DeviceLabel   string            `json:"deviceLabel"`
	PicoConnected bool              `json:"picoConnected"`
	PicoPhase     string            `json:"picoPhase"`
	State         PadState          `json:"state"`
	ConnectedAt   int64             `json:"connectedAt"`
	ws            *WSConn
	teco          *TecoNativeClient
}

type Server struct {
	port        int
	udpHostPort int
	tcpHostPort int
	picoHost    string

	mu      sync.Mutex
	players map[int]*PlayerRecord
	hosts   map[*WSConn]bool
}

func NewServer(port, udpPort, tcpPort int, picoHost string) *Server {
	return &Server{
		port:        port,
		udpHostPort: udpPort,
		tcpHostPort: tcpPort,
		picoHost:    picoHost,
		players:     make(map[int]*PlayerRecord),
		hosts:       make(map[*WSConn]bool),
	}
}

func getLocalIPv4s() []LANAddr {
	var addrs []LANAddr
	ifaces, _ := net.Interfaces()
	for _, iface := range ifaces {
		if (iface.Flags&net.FlagUp) == 0 || (iface.Flags&net.FlagLoopback) != 0 {
			continue
		}
		list, _ := iface.Addrs()
		for _, a := range list {
			ipNet, ok := a.(*net.IPNet)
			if !ok {
				continue
			}
			ip4 := ipNet.IP.To4()
			if ip4 == nil || ip4.IsLoopback() {
				continue
			}
			addrs = append(addrs, LANAddr{Name: iface.Name, Address: ip4.String()})
		}
	}
	score := func(ip string) int {
		if strings.HasPrefix(ip, "192.168.") {
			return 0
		}
		if strings.HasPrefix(ip, "10.") {
			return 1
		}
		return 2
	}
	sort.Slice(addrs, func(i, j int) bool {
		return score(addrs[i].Address) < score(addrs[j].Address)
	})
	return addrs
}

func (s *Server) buildMetaLocked() map[string]any {
	addrs := getLocalIPv4s()
	primary := "127.0.0.1"
	if len(addrs) > 0 {
		primary = addrs[0].Address
	}
	readyCount := 0
	discoveredHost := ""
	for _, p := range s.players {
		if p.teco != nil {
			st := p.teco.Status()
			if st.Connected {
				readyCount++
			}
			if st.HostAddress != "" && discoveredHost == "" {
				discoveredHost = st.HostAddress
			}
		}
	}
	return map[string]any{
		"port":                   s.port,
		"primaryIp":              primary,
		"addresses":              addrs,
		"controllerUrl":          fmt.Sprintf("http://%s:%d/", primary, s.port),
		"hostUrl":                fmt.Sprintf("http://127.0.0.1:%d/host", s.port),
		"maxPlayers":             maxPlayers,
		"virtualBridgeConnected": false,
		"tecoNative": map[string]any{
			"enabled":        true,
			"udpHostPort":    s.udpHostPort,
			"tcpHostPort":    s.tcpHostPort,
			"discoveredHost": discoveredHost,
			"readyCount":     readyCount,
		},
	}
}

func (s *Server) serializePlayersLocked() []PlayerRecord {
	out := make([]PlayerRecord, 0, len(s.players))
	for slot := 1; slot <= maxPlayers; slot++ {
		if p, ok := s.players[slot]; ok {
			copyRec := *p
			if p.teco != nil {
				st := p.teco.Status()
				copyRec.PicoConnected = st.Connected
				copyRec.PicoPhase = st.Phase
			}
			out = append(out, copyRec)
		}
	}
	return out
}

func (s *Server) broadcastHostsLocked(msg any) {
	raw, err := json.Marshal(msg)
	if err != nil {
		return
	}
	for h := range s.hosts {
		_ = h.WriteText(raw)
	}
}

func (s *Server) findFreeSlotLocked(pref int) int {
	if pref >= 1 && pref <= maxPlayers {
		if _, used := s.players[pref]; !used {
			return pref
		}
	}
	for slot := 1; slot <= maxPlayers; slot++ {
		if _, used := s.players[slot]; !used {
			return slot
		}
	}
	return 0
}

func (s *Server) handleWS(w http.ResponseWriter, r *http.Request) {
	ws, err := UpgradeWebSocket(w, r)
	if err != nil {
		return
	}
	defer ws.Close()

	role := r.URL.Query().Get("role")
	if role == "host" {
		s.mu.Lock()
		s.hosts[ws] = true
		initMsg, _ := json.Marshal(map[string]any{
			"type":    "init",
			"meta":    s.buildMetaLocked(),
			"players": s.serializePlayersLocked(),
		})
		s.mu.Unlock()
		_ = ws.WriteText(initMsg)

		for {
			raw, err := ws.ReadMessage()
			if err != nil {
				break
			}
			var m struct {
				Type string `json:"type"`
				Slot int    `json:"slot"`
			}
			if json.Unmarshal(raw, &m) == nil && m.Type == "kick" {
				s.mu.Lock()
				if p, ok := s.players[m.Slot]; ok {
					_ = p.ws.Close()
				}
				s.mu.Unlock()
			}
		}

		s.mu.Lock()
		delete(s.hosts, ws)
		s.mu.Unlock()
		return
	}

	// Player WebSocket loop
	assignedSlot := 0
	defer func() {
		if assignedSlot > 0 {
			s.mu.Lock()
			if p, ok := s.players[assignedSlot]; ok && p.ws == ws {
				if p.teco != nil {
					p.teco.Stop()
				}
				delete(s.players, assignedSlot)
				s.broadcastHostsLocked(map[string]any{
					"type":    "players",
					"players": s.serializePlayersLocked(),
				})
				s.broadcastHostsLocked(map[string]any{
					"type": "meta",
					"meta": s.buildMetaLocked(),
				})
			}
			s.mu.Unlock()
		}
	}()

	for {
		raw, err := ws.ReadMessage()
		if err != nil {
			return
		}
		var env struct {
			Type          string   `json:"type"`
			ClientID      string   `json:"clientId"`
			PreferredSlot int      `json:"preferredSlot"`
			InputSource   string   `json:"inputSource"`
			DeviceLabel   string   `json:"deviceLabel"`
			Src           string   `json:"src"`
			S             PadState `json:"s"`
		}
		if err := json.Unmarshal(raw, &env); err != nil {
			continue
		}

		switch env.Type {
		case "hello":
			s.mu.Lock()
			slot := s.findFreeSlotLocked(env.PreferredSlot)
			if slot == 0 {
				s.mu.Unlock()
				fullMsg, _ := json.Marshal(map[string]any{"type": "full", "maxPlayers": maxPlayers})
				_ = ws.WriteText(fullMsg)
				return
			}
			assignedSlot = slot
			cid := env.ClientID
			if cid == "" {
				cid = fmt.Sprintf("p%d", slot)
			}
			src := env.InputSource
			if src == "" {
				src = "touch"
			}
			dev := env.DeviceLabel
			if dev == "" {
				dev = "Web"
			}

			rec := &PlayerRecord{
				Slot:        slot,
				ID:          cid,
				InputSource: src,
				DeviceLabel: dev,
				ConnectedAt: time.Now().UnixMilli(),
				ws:          ws,
			}

			client := NewTecoNativeClient(slot, s.udpHostPort, s.tcpHostPort, s.picoHost, func(st TecoSlotStatus) {
				s.mu.Lock()
				if cur, ok := s.players[slot]; ok && cur.ws == ws {
					cur.PicoConnected = st.Connected
					cur.PicoPhase = st.Phase
					msg, _ := json.Marshal(map[string]any{
						"type":      "pico_status",
						"connected": st.Connected,
						"phase":     st.Phase,
					})
					_ = ws.WriteText(msg)
					s.broadcastHostsLocked(map[string]any{"type": "meta", "meta": s.buildMetaLocked()})
					s.broadcastHostsLocked(map[string]any{"type": "players", "players": s.serializePlayersLocked()})
				}
				s.mu.Unlock()
			})
			rec.teco = client
			s.players[slot] = rec
			s.broadcastHostsLocked(map[string]any{"type": "players", "players": s.serializePlayersLocked()})
			s.mu.Unlock()

			assignedMsg, _ := json.Marshal(map[string]any{
				"type":          "assigned",
				"slot":          slot,
				"picoConnected": false,
			})
			_ = ws.WriteText(assignedMsg)
			client.Start()

		case "input":
			if assignedSlot == 0 {
				continue
			}
			s.mu.Lock()
			p, ok := s.players[assignedSlot]
			if ok {
				p.State = env.S
				if env.Src != "" {
					p.InputSource = env.Src
				}
				teco := p.teco
				s.broadcastHostsLocked(map[string]any{
					"type":  "input",
					"slot":  assignedSlot,
					"src":   p.InputSource,
					"state": p.State,
				})
				s.mu.Unlock()
				if teco != nil {
					teco.UpdateState(env.S)
				}
			} else {
				s.mu.Unlock()
			}
		}
	}
}

func openBrowser(url string) {
	var cmd *exec.Cmd
	switch runtime.GOOS {
	case "windows":
		cmd = exec.Command("rundll32", "url.dll,FileProtocolHandler", url)
	case "darwin":
		cmd = exec.Command("open", url)
	default:
		cmd = exec.Command("xdg-open", url)
	}
	_ = cmd.Start()
}

func main() {
	port := flag.Int("port", 8765, "HTTP/WebSocket LAN port")
	udpPort := flag.Int("teco-udp", TecoUDPHostPort, "PICO PARK UDP host port")
	tcpPort := flag.Int("teco-tcp", TecoTCPHostPort, "PICO PARK TCP host port")
	picoHost := flag.String("pico-host", "", "Optional explicit PICO PARK IP (auto-discovers by default)")
	noOpen := flag.Bool("no-open", false, "Do not auto-open Host QR browser page")
	flag.Parse()

	srv := NewServer(*port, *udpPort, *tcpPort, *picoHost)
	publicSub, err := fs.Sub(webtecogamepad.PublicFS, "public")
	if err != nil {
		fmt.Fprintf(os.Stderr, "Failed to load embedded web files: %v\n", err)
		os.Exit(1)
	}
	fileServer := http.FileServer(http.FS(publicSub))

	mux := http.NewServeMux()
	mux.HandleFunc("/ws", srv.handleWS)
	mux.HandleFunc("/api/info", func(w http.ResponseWriter, _ *http.Request) {
		srv.mu.Lock()
		payload := map[string]any{
			"meta":    srv.buildMetaLocked(),
			"players": srv.serializePlayersLocked(),
		}
		srv.mu.Unlock()
		w.Header().Set("Content-Type", "application/json; charset=utf-8")
		w.Header().Set("Cache-Control", "no-store")
		_ = json.NewEncoder(w).Encode(payload)
	})
	mux.HandleFunc("/api/qr.svg", func(w http.ResponseWriter, r *http.Request) {
		target := r.URL.Query().Get("url")
		if target == "" {
			srv.mu.Lock()
			target = srv.buildMetaLocked()["controllerUrl"].(string)
			srv.mu.Unlock()
		}
		svg, err := generateQRSvg(target)
		if err != nil {
			http.Error(w, err.Error(), http.StatusBadRequest)
			return
		}
		w.Header().Set("Content-Type", "image/svg+xml")
		w.Header().Set("Cache-Control", "no-store")
		_, _ = w.Write([]byte(svg))
	})
	mux.HandleFunc("/host", func(w http.ResponseWriter, r *http.Request) {
		r2 := r.Clone(r.Context())
		r2.URL.Path = "/host.html"
		fileServer.ServeHTTP(w, r2)
	})
	mux.HandleFunc("/host/", func(w http.ResponseWriter, r *http.Request) {
		r2 := r.Clone(r.Context())
		r2.URL.Path = "/host.html"
		fileServer.ServeHTTP(w, r2)
	})
	mux.Handle("/", fileServer)

	addr := fmt.Sprintf("0.0.0.0:%d", *port)
	ln, err := net.Listen("tcp", addr)
	if err != nil {
		fmt.Fprintf(os.Stderr, "Failed to listen on %s: %v\n", addr, err)
		os.Exit(1)
	}

	srv.mu.Lock()
	meta := srv.buildMetaLocked()
	srv.mu.Unlock()

	fmt.Println("\n=======================================================")
	fmt.Println("  TecoWebBridge — Portable Native PICO PARK Web Bridge")
	fmt.Println("=======================================================")
	fmt.Printf("  Host QR Page   : %s\n", meta["hostUrl"])
	fmt.Printf("  Gamepad URL    : %s\n", meta["controllerUrl"])
	if list, ok := meta["addresses"].([]LANAddr); ok && len(list) > 1 {
		for _, a := range list {
			fmt.Printf("    - http://%s:%d/ (%s)\n", a.Address, *port, a.Name)
		}
	}
	fmt.Printf("  Native Teco    : UDP %d + TCP %d (Auto-Discovery)\n", *udpPort, *tcpPort)
	fmt.Println("=======================================================")
	fmt.Println("  Keep this window open while playing PICO PARK.")
	fmt.Println("  Press Ctrl+C to close.")
	fmt.Println()

	if !*noOpen {
		go func() {
			time.Sleep(350 * time.Millisecond)
			openBrowser(meta["hostUrl"].(string))
		}()
	}

	httpSrv := &http.Server{Handler: mux}
	go func() {
		sigCh := make(chan os.Signal, 1)
		signal.Notify(sigCh, os.Interrupt, syscall.SIGTERM)
		<-sigCh
		srv.mu.Lock()
		for _, p := range srv.players {
			if p.teco != nil {
				p.teco.Stop()
			}
		}
		srv.mu.Unlock()
		_ = httpSrv.Close()
		os.Exit(0)
	}()

	if err := httpSrv.Serve(ln); err != nil && err != http.ErrServerClosed {
		fmt.Fprintf(os.Stderr, "Server error: %v\n", err)
		os.Exit(1)
	}
}
