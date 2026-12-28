package main

import "golang.org/x/sys/unix"

func pinUnicast(fd uintptr, index int) error {
	return unix.SetsockoptInt(int(fd), unix.IPPROTO_IP, unix.IP_UNICAST_IF, index)
}
