package main

import (
	"bytes"
	"crypto/hmac"
	"crypto/rand"
	"crypto/sha256"
	"encoding/binary"
	"encoding/hex"
	"encoding/json"
	"errors"
	"io"
	"net"
	"time"
	"unicode/utf8"
)

const (
	chunkSize  = 16 << 10
	maxControl = 256<<10 + 6 // clipboard envelope
	maxPayload = 32 << 20
)

var le = binary.LittleEndian
var errProtocol = errors.New("invalid LRC frame")

func frame(payload []byte) []byte {
	out := make([]byte, 4, len(payload)+4)
	le.PutUint32(out, uint32(len(payload)))
	return append(out, payload...)
}

func readSize(r io.Reader, maxSize uint32) (int, error) {
	var buf [4]byte
	if _, err := io.ReadFull(r, buf[:]); err != nil {
		return 0, err
	}
	size := le.Uint32(buf[:])
	if size == 0 || size > maxSize {
		return 0, errProtocol
	}
	return int(size), nil
}

func readFrame(r io.Reader, maxSize uint32) ([]byte, error) {
	size, err := readSize(r, maxSize)
	if err != nil {
		return nil, err
	}
	buf := make([]byte, size)
	_, err = io.ReadFull(r, buf)
	return buf, err
}

// Same canonical transcript as lrc_transport::account::proof. The directory
// secret is the ASCII hex string, not its decoded bytes.
func proof(secret, role string, client, server []byte) []byte {
	mac := hmac.New(sha256.New, []byte(secret))
	mac.Write([]byte("LRC/session/v1/" + role))
	mac.Write(client)
	mac.Write(server)
	return mac.Sum(nil)
}

func authenticate(host net.Conn, session, secret string) (string, error) {
	if err := host.SetDeadline(time.Now().Add(6 * time.Second)); err != nil {
		return "", err
	}
	id, err := hex.DecodeString(session)
	if err != nil || len(id) != 16 || !hexString(secret, 64) {
		return "", errProtocol
	}
	hello := make([]byte, 36)
	hello[0] = 5 // SessionHello
	le.PutUint16(hello[1:], 1)
	copy(hello[3:19], id)
	rand.Read(hello[19:35])
	hello[35] = 2 // SessionRoute::Tcp (loopback managed host)
	if _, err = host.Write(frame(hello)); err != nil {
		return "", err
	}
	server, err := readFrame(host, 29)
	if err != nil || len(server) != 29 || server[0] != 2 || le.Uint16(server[1:]) != 1 {
		return "", errProtocol
	}
	width, height := le.Uint32(server[3:]), le.Uint32(server[7:])
	if width == 0 || height == 0 || width > 16384 || height > 16384 {
		return "", errProtocol
	}
	reply, err := readFrame(host, 33)
	if err != nil || len(reply) != 33 || reply[0] != 6 || !hmac.Equal(reply[1:], proof(secret, "host", hello, server)) {
		return "", errProtocol
	}
	if _, err = host.Write(frame(append([]byte{3}, proof(secret, "controller", hello, server)...))); err != nil {
		return "", err
	}
	auth, err := readFrame(host, 3)
	if err != nil || !bytes.Equal(auth, []byte{4, 1, 0}) {
		return "", errProtocol
	}
	status, _ := json.Marshal(map[string]any{"type": "connected", "path": "webrtc", "version": 1, "width": width, "height": height, "rotation": le.Uint16(server[11:])})
	return string(status), host.SetDeadline(time.Time{})
}

// Restrict browser traffic to the gateway's v1 controller message set. A
// second SessionHello, auth exchange or arbitrary TCP stream is never valid.
func control(data []byte) bool {
	n := len(data)
	if n == 0 {
		return false
	}
	switch data[0] {
	case 0x08:
		return n == 11 // ClientCaps
	case 0x13:
		return n == 13 // VideoAck
	case 0x20: // InputEvent
		sizes := [...]int{10, 12, 14, 6, 7}
		return n >= 2 && int(data[1]) < len(sizes) && n == sizes[data[1]]
	case 0x21: // TextCommit
		return n >= 14 && n <= 14+(16<<10) && data[9] < 2 && int(le.Uint32(data[10:])) == n-14 && utf8.Valid(data[14:])
	case 0x23:
		return n == 12 && data[11]&^3 == 0 // WindowKey
	case 0x30:
		return n == 1 // RequestFull
	case 0x31:
		return n == 2 // SelectDisplay
	case 0x34:
		return n == 5 // SelectWindow
	case 0x36:
		return n == 3 // FrameRate
	case 0x37:
		return n >= 6 && n <= maxControl && int(le.Uint32(data[2:])) == n-6 && utf8.Valid(data[6:]) // Clipboard
	case 0x40, 0x41:
		return n == 9 // Ping, Pong
	}
	return false
}

// Only this goroutine writes to the authenticated TCP stream. Wait for
// native ICE liveness between complete frames, never inside a split control.
func forwardControls(host net.Conn, in *browserStream, ticks <-chan time.Time, live func() bool) {
	var lastPing time.Time
	for in.authenticated.Load() && in.ctx.Err() == nil {
		var data []byte
		if len(in.current) == 0 {
			select {
			case <-in.ctx.Done():
				return
			case in.current = <-in.packets:
			case <-ticks:
				if !live() || time.Since(lastPing) < 2*time.Second {
					continue
				}
				// Background tabs may suspend JS timers. A zero timestamp
				// excludes this Pong from browser RTT, but its bytes still
				// reach the browser for cumulative video acknowledgments.
				data = []byte{0x40, 0, 0, 0, 0, 0, 0, 0, 0}
			}
		}
		if data == nil {
			var err error
			data, err = readFrame(in, maxControl)
			if err != nil || !control(data) {
				return
			}
			if data[0] == 0x40 {
				lastPing = time.Now()
			}
		}
		if in.ctx.Err() != nil || host.SetWriteDeadline(time.Now().Add(4*time.Second)) != nil {
			return
		}
		if _, err := host.Write(frame(data)); err != nil {
			return
		}
	}
}
