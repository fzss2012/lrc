package main

import (
	"encoding/binary"
	"net"
	"testing"

	"golang.org/x/sys/unix"
)

func TestHostAndSTUNSocketsUseSameInterface(t *testing.T) {
	iface := preferredInterface("signal", "stun:127.0.0.1:7801")
	if iface == nil {
		t.Fatal("no loopback route")
	}
	network := pinnedNet{index: iface.Index}
	// Pion asks for "udp" for host candidates and "udp4" for STUN.
	for _, name := range []string{"udp", "udp4"} {
		socket, err := network.ListenUDP(name, &net.UDPAddr{IP: net.IPv4(127, 0, 0, 1)})
		if err != nil {
			t.Fatal(err)
		}
		defer socket.Close()
		raw, err := socket.(*net.UDPConn).SyscallConn()
		if err != nil {
			t.Fatal(err)
		}
		var option int
		var sockErr error
		err = raw.Control(func(fd uintptr) {
			option, sockErr = unix.GetsockoptInt(int(fd), unix.IPPROTO_IP, unix.IP_UNICAST_IF)
		})
		var encoded [4]byte
		binary.NativeEndian.PutUint32(encoded[:], uint32(option))
		if err != nil || sockErr != nil || int(binary.BigEndian.Uint32(encoded[:])) != iface.Index {
			t.Fatalf("interface not pinned on %s socket", name)
		}
	}
}
