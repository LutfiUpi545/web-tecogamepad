package main

import (
	"encoding/binary"
	"fmt"
	"net"
	"sync"
	"time"
)

const (
	TecoUDPHostPort = 61515
	TecoTCPHostPort = 61516
	TecoPacketTag   = 0xABCD
	TecoForceSend   = time.Second
	TecoRedundant   = 3
)

type PadState struct {
	Up    bool `json:"up"`
	Down  bool `json:"down"`
	Left  bool `json:"left"`
	Right bool `json:"right"`
	A     bool `json:"a"`
	B     bool `json:"b"`
	Start bool `json:"start"`
}

func encodeKeyMask(s PadState) uint32 {
	var key uint32
	if s.Up {
		key |= 1 << 0
	}
	if s.Down {
		key |= 1 << 1
	}
	if s.Left {
		key |= 1 << 2
	}
	if s.Right {
		key |= 1 << 3
	}
	if s.Start {
		key |= 1 << 4
	}
	if s.A {
		key |= 1 << 6
	}
	if s.B {
		key |= 1 << 7
	}
	return key
}

func encodePingPacket() []byte {
	buf := make([]byte, 16)
	binary.LittleEndian.PutUint32(buf[0:4], 16)
	binary.LittleEndian.PutUint16(buf[6:8], TecoPacketTag)
	return buf
}

func encodeInputPacket(seq uint16, keyMask uint32) []byte {
	buf := make([]byte, 20)
	binary.LittleEndian.PutUint32(buf[0:4], 20)
	binary.LittleEndian.PutUint16(buf[6:8], TecoPacketTag)
	binary.LittleEndian.PutUint16(buf[8:10], 1) // VC_PACKET_MAIN
	buf[10] = 0                                 // VC_PACKET_SUB_INPUT1
	binary.LittleEndian.PutUint16(buf[12:14], seq)
	binary.LittleEndian.PutUint32(buf[16:20], keyMask)
	return buf
}

func getBroadcastTargets(explicitHost string) []string {
	if explicitHost != "" {
		return []string{explicitHost}
	}
	seen := map[string]bool{
		"127.0.0.1":       true,
		"255.255.255.255": true,
	}
	ifaces, _ := net.Interfaces()
	for _, iface := range ifaces {
		if (iface.Flags&net.FlagUp) == 0 || (iface.Flags&net.FlagLoopback) != 0 {
			continue
		}
		addrs, _ := iface.Addrs()
		for _, a := range addrs {
			ipNet, ok := a.(*net.IPNet)
			if !ok {
				continue
			}
			ip4 := ipNet.IP.To4()
			if ip4 == nil || len(ipNet.Mask) != 4 {
				continue
			}
			seen[ip4.String()] = true
			bcast := net.IPv4(
				ip4[0]|^ipNet.Mask[0],
				ip4[1]|^ipNet.Mask[1],
				ip4[2]|^ipNet.Mask[2],
				ip4[3]|^ipNet.Mask[3],
			)
			seen[bcast.String()] = true
		}
	}
	out := make([]string, 0, len(seen))
	for k := range seen {
		out = append(out, k)
	}
	return out
}

type TecoSlotStatus struct {
	Slot        int    `json:"slot"`
	Phase       string `json:"phase"`
	Connected   bool   `json:"connected"`
	HostAddress string `json:"hostAddress"`
	LocalAddr   string `json:"localAddress"`
}

// TecoNativeClient mirrors original TecoGamePad InputClient.cs byte-for-byte.
type TecoNativeClient struct {
	slot         int
	udpHostPort  int
	tcpHostPort  int
	explicitHost string
	onStatus     func(TecoSlotStatus)

	mu          sync.Mutex
	phase       string
	hostIP      string
	hostUDPPort int
	localIP     string
	seqTime     uint16
	currentKey  uint32
	udpSender   *net.UDPConn
	hostUDPAddr *net.UDPAddr
	tcpConn     net.Conn
	stopCh      chan struct{}
	stopped     bool
}

func NewTecoNativeClient(slot, udpPort, tcpPort int, explicitHost string, onStatus func(TecoSlotStatus)) *TecoNativeClient {
	return &TecoNativeClient{
		slot:         slot,
		udpHostPort:  udpPort,
		tcpHostPort:  tcpPort,
		explicitHost: explicitHost,
		onStatus:     onStatus,
		phase:        "INIT",
		stopCh:       make(chan struct{}),
	}
}

func (c *TecoNativeClient) Start() {
	go c.runLoop()
}

func (c *TecoNativeClient) Stop() {
	c.mu.Lock()
	if c.stopped {
		c.mu.Unlock()
		return
	}
	c.stopped = true
	close(c.stopCh)
	c.closeSocketsLocked()
	c.phase = "CLOSED"
	c.mu.Unlock()
}

func (c *TecoNativeClient) Status() TecoSlotStatus {
	c.mu.Lock()
	defer c.mu.Unlock()
	return TecoSlotStatus{
		Slot:        c.slot,
		Phase:       c.phase,
		Connected:   c.phase == "READY",
		HostAddress: c.hostIP,
		LocalAddr:   c.localIP,
	}
}

func (c *TecoNativeClient) notifyStatus() {
	if c.onStatus != nil {
		c.onStatus(c.Status())
	}
}

func (c *TecoNativeClient) closeSocketsLocked() {
	if c.udpSender != nil {
		_ = c.udpSender.Close()
		c.udpSender = nil
	}
	if c.tcpConn != nil {
		_ = c.tcpConn.Close()
		c.tcpConn = nil
	}
}

func (c *TecoNativeClient) runLoop() {
	for {
		select {
		case <-c.stopCh:
			return
		default:
		}

		// Phase 1: UDP Discovery Ping -> wait for PICO PARK reply
		c.mu.Lock()
		c.closeSocketsLocked()
		c.phase = "DISCOVERING"
		c.hostIP = ""
		c.mu.Unlock()
		c.notifyStatus()

		hostIP, hostPort, ok := c.discoverHost()
		if !ok {
			return
		}

		// Phase 2: TCP Session Connect (port 61516) + UDP Sender (port 61515)
		c.mu.Lock()
		c.phase = "CONNECTING_TCP"
		c.hostIP = hostIP
		c.hostUDPPort = hostPort
		c.mu.Unlock()
		c.notifyStatus()

		tcpConn, localIP, err := c.dialTCP(hostIP)
		if err != nil {
			select {
			case <-c.stopCh:
				return
			case <-time.After(1500 * time.Millisecond):
				continue
			}
		}

		udpSender, err := c.openUDPSender(localIP)
		if err != nil {
			_ = tcpConn.Close()
			select {
			case <-c.stopCh:
				return
			case <-time.After(1500 * time.Millisecond):
				continue
			}
		}

		hostUDPAddr := &net.UDPAddr{IP: net.ParseIP(hostIP), Port: hostPort}

		c.mu.Lock()
		if c.stopped {
			c.mu.Unlock()
			_ = tcpConn.Close()
			_ = udpSender.Close()
			return
		}
		c.tcpConn = tcpConn
		c.udpSender = udpSender
		c.hostUDPAddr = hostUDPAddr
		c.localIP = localIP
		c.phase = "READY"
		key := c.currentKey
		c.mu.Unlock()
		c.notifyStatus()

		// Send initial state + keepalive loop while monitoring TCP connection liveness
		c.transmit(key, false)
		c.monitorReady(tcpConn)

		select {
		case <-c.stopCh:
			return
		case <-time.After(1200 * time.Millisecond):
		}
	}
}

func (c *TecoNativeClient) discoverHost() (string, int, bool) {
	conn, err := net.ListenUDP("udp4", &net.UDPAddr{IP: net.IPv4zero, Port: 0})
	if err != nil {
		return "", 0, false
	}
	defer conn.Close()

	ping := encodePingPacket()
	recvCh := make(chan *net.UDPAddr, 1)

	go func() {
		buf := make([]byte, 256)
		for {
			_, addr, err := conn.ReadFromUDP(buf)
			if err != nil {
				return
			}
			select {
			case recvCh <- addr:
			default:
			}
			return
		}
	}()

	sendPings := func() {
		for _, target := range getBroadcastTargets(c.explicitHost) {
			dst := &net.UDPAddr{IP: net.ParseIP(target), Port: c.udpHostPort}
			if dst.IP != nil {
				_, _ = conn.WriteToUDP(ping, dst)
			}
		}
	}

	sendPings()
	ticker := time.NewTicker(500 * time.Millisecond)
	defer ticker.Stop()

	for {
		select {
		case <-c.stopCh:
			return "", 0, false
		case addr := <-recvCh:
			port := addr.Port
			if port == 0 {
				port = c.udpHostPort
			}
			return addr.IP.String(), port, true
		case <-ticker.C:
			sendPings()
		}
	}
}

func (c *TecoNativeClient) dialTCP(hostIP string) (net.Conn, string, error) {
	target := fmt.Sprintf("%s:%d", hostIP, c.tcpHostPort)
	// When PICO PARK is local (127.0.0.1), bind slot N to unique 127.0.0.N loopback IP
	// so PICO PARK sees up to 8 distinct TecoGamePad devices cleanly!
	if hostIP == "127.0.0.1" && c.slot >= 1 && c.slot <= 8 {
		alias := fmt.Sprintf("127.0.0.%d", c.slot)
		dialer := net.Dialer{
			Timeout:   4 * time.Second,
			LocalAddr: &net.TCPAddr{IP: net.ParseIP(alias), Port: 0},
		}
		if conn, err := dialer.Dial("tcp4", target); err == nil {
			if tc, ok := conn.(*net.TCPConn); ok {
				_ = tc.SetNoDelay(true)
				_ = tc.SetKeepAlive(true)
			}
			return conn, alias, nil
		}
	}
	dialer := net.Dialer{Timeout: 4 * time.Second}
	conn, err := dialer.Dial("tcp4", target)
	if err != nil {
		return nil, "", err
	}
	if tc, ok := conn.(*net.TCPConn); ok {
		_ = tc.SetNoDelay(true)
		_ = tc.SetKeepAlive(true)
	}
	return conn, "", nil
}

func (c *TecoNativeClient) openUDPSender(localIP string) (*net.UDPConn, error) {
	var laddr *net.UDPAddr
	if localIP != "" {
		laddr = &net.UDPAddr{IP: net.ParseIP(localIP), Port: 0}
	} else {
		laddr = &net.UDPAddr{IP: net.IPv4zero, Port: 0}
	}
	return net.ListenUDP("udp4", laddr)
}

func (c *TecoNativeClient) monitorReady(tcpConn net.Conn) {
	closedCh := make(chan struct{})
	go func() {
		buf := make([]byte, 64)
		for {
			if _, err := tcpConn.Read(buf); err != nil {
				close(closedCh)
				return
			}
		}
	}()

	ticker := time.NewTicker(TecoForceSend)
	defer ticker.Stop()

	for {
		select {
		case <-c.stopCh:
			return
		case <-closedCh:
			return
		case <-ticker.C:
			c.mu.Lock()
			key := c.currentKey
			c.mu.Unlock()
			c.transmit(key, false)
		}
	}
}

func (c *TecoNativeClient) UpdateState(s PadState) {
	nextKey := encodeKeyMask(s)
	c.mu.Lock()
	if nextKey == c.currentKey {
		c.mu.Unlock()
		return
	}
	c.currentKey = nextKey
	ready := c.phase == "READY"
	c.mu.Unlock()
	if ready {
		c.transmit(nextKey, true)
	}
}

func (c *TecoNativeClient) transmit(keyMask uint32, incSeq bool) {
	c.mu.Lock()
	if c.phase != "READY" || c.udpSender == nil || c.hostUDPAddr == nil {
		c.mu.Unlock()
		return
	}
	if incSeq {
		c.seqTime++
	}
	pkt := encodeInputPacket(c.seqTime, keyMask)
	sender := c.udpSender
	dst := c.hostUDPAddr
	c.mu.Unlock()

	for i := 0; i < TecoRedundant; i++ {
		_, _ = sender.WriteToUDP(pkt, dst)
	}
}
