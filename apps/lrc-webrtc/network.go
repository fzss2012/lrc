package main

import (
	"encoding/binary"
	"log"
	"net"
	"os"
	"strconv"
	"strings"

	"github.com/pion/transport/v5"
	"github.com/pion/transport/v5/stdnet"
	"github.com/pion/webrtc/v4"
)

// Resolve "signal" using the kernel's source-address selection, without
// transmitting anything. The STUN endpoint is the LRC signaling host.
func preferredInterface(setting, stun string) *net.Interface {
	if strings.EqualFold(setting, "signal") {
		route, err := net.Dial("udp4", strings.TrimPrefix(stun, "stun:"))
		if err != nil {
			return nil
		}
		defer route.Close()
		src := route.LocalAddr().(*net.UDPAddr).IP
		list, _ := net.Interfaces()
		for _, iface := range list {
			addrs, _ := iface.Addrs()
			for _, addr := range addrs {
				if n, ok := addr.(*net.IPNet); ok && n.IP.Equal(src) {
					return &iface
				}
			}
		}
		return nil
	}
	if s, ok := strings.CutPrefix(setting, "index:"); ok {
		i, err := strconv.Atoi(s)
		if err != nil || i <= 0 {
			return nil
		}
		iface, _ := net.InterfaceByIndex(i)
		return iface
	}
	iface, _ := net.InterfaceByName(setting)
	return iface
}

// Pion uses ListenUDP for both local ICE and STUN-reflexive candidates.
// Binding the same interface for both avoids advertising a VPN route when
// the candidate was obtained on a different physical interface.
type pinnedNet struct {
	*stdnet.Net
	index int
}

func (n *pinnedNet) ListenUDP(network string, addr *net.UDPAddr) (transport.UDPConn, error) {
	conn, err := net.ListenUDP(network, addr)
	if err != nil {
		return nil, err
	}
	if conn.LocalAddr().(*net.UDPAddr).IP.To4() != nil {
		var opt [4]byte
		binary.BigEndian.PutUint32(opt[:], uint32(n.index))
		raw, err := conn.SyscallConn()
		var setErr error
		if err == nil {
			err = raw.Control(func(fd uintptr) { setErr = pinUnicast(fd, int(binary.NativeEndian.Uint32(opt[:]))) })
		}
		if err != nil || setErr != nil {
			log.Print("WebRTC UDP interface pin unavailable; using bound source address")
		}
	}
	return conn, nil
}

// Report whether STUN is restricted to a single IPv4 source. Pion gathers
// once per URL *per address*, including aliases on the same interface.
func configureNetwork(s *webrtc.SettingEngine, stun string) bool {
	s.SetNetworkTypes([]webrtc.NetworkType{webrtc.NetworkTypeUDP4, webrtc.NetworkTypeUDP6})
	s.SetRemoteIPFilter(net.IP.IsGlobalUnicast)
	mode := strings.TrimSpace(os.Getenv("LRC_UDP_INTERFACE"))
	if mode == "" || strings.EqualFold(mode, "off") {
		return false
	}
	iface := preferredInterface(mode, stun)
	base, err := stdnet.NewNet()
	if err != nil || iface == nil || iface.Flags&net.FlagUp == 0 || iface.Flags&net.FlagLoopback != 0 {
		log.Print("WebRTC interface unavailable; using default ICE candidates")
		return false
	}
	s.SetInterfaceFilter(func(name string) bool { return name == iface.Name })
	s.SetNet(&pinnedNet{base, iface.Index})
	log.Printf("WebRTC ICE interface index=%d", iface.Index)
	addrs, err := iface.Addrs()
	ipv4 := 0
	for _, addr := range addrs {
		if n, ok := addr.(*net.IPNet); ok && n.IP.To4() != nil {
			ipv4++
		}
	}
	return err == nil && ipv4 == 1
}
