package main

import "golang.org/x/sys/windows"

func pinUnicast(fd uintptr, index int) error {
	const ipUnicastIF = 31 // Winsock IP_UNICAST_IF
	return windows.SetsockoptInt(windows.Handle(fd), windows.IPPROTO_IP, ipUnicastIF, index)
}
