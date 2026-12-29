package main

import (
	"context"
	"net"
	"strings"
	"testing"
	"time"

	"github.com/pion/ice/v4"
	"github.com/pion/stun/v4"
	"github.com/pion/webrtc/v4"
)

func TestUnpinnedRetry(t *testing.T) {
	const server = "stun:192.0.2.1:7801"
	for _, mode := range []string{"", "off", "index:0"} {
		t.Setenv("LRC_UDP_INTERFACE", mode)
		pc, err := newConnection(server, true)
		if err != nil {
			t.Fatal(err)
		}
		servers := pc.GetConfiguration().ICEServers
		pc.Close()
		if len(servers) != 1 || len(servers[0].URLs) != 1 || servers[0].URLs[0] != server {
			t.Fatalf("unexpected STUN configuration for %q", mode)
		}
	}
}

// Bind a test-only STUN responder on a local address that Pion can gather.
// Return exactly the source endpoint of each request, without simulating NAT.
func localSTUN(t *testing.T) (string, net.IP, <-chan int) {
	t.Helper()
	interfaces, err := net.Interfaces()
	if err != nil {
		t.Fatal(err)
	}
	var ip net.IP
	for _, iface := range interfaces {
		if iface.Flags&net.FlagUp == 0 || iface.Flags&net.FlagLoopback != 0 {
			continue
		}
		addrs, _ := iface.Addrs()
		var v4 []net.IP
		for _, addr := range addrs {
			if a, ok := addr.(*net.IPNet); ok && a.IP.To4() != nil {
				v4 = append(v4, a.IP)
			}
		}
		if len(v4) == 1 && v4[0].IsGlobalUnicast() {
			ip = v4[0]
			break
		}
	}
	if ip == nil {
		t.Skip("no active interface with one usable IPv4 address")
	}
	conn, err := net.ListenUDP("udp4", &net.UDPAddr{IP: ip})
	if err != nil {
		t.Fatal(err)
	}
	ports := make(chan int, 16)
	t.Cleanup(func() { conn.Close() })
	go func() {
		buf := make([]byte, 1500)
		for {
			n, from, err := conn.ReadFromUDP(buf)
			if err != nil {
				return
			}
			req := &stun.Message{Raw: buf[:n]}
			if !from.IP.Equal(ip) || req.Decode() != nil || req.Type != stun.BindingRequest {
				continue
			}
			response := stun.MustBuild(req, stun.BindingSuccess, &stun.XORMappedAddress{IP: from.IP, Port: from.Port})
			ports <- from.Port
			conn.WriteToUDP(response.Raw, from)
		}
	}()
	return "stun:" + conn.LocalAddr().String(), ip, ports
}

func TestSTUNMappings(t *testing.T) {
	for _, retry := range []bool{false, true} {
		name, want := "initial", 1
		if retry {
			name, want = "retry", 3
		}
		t.Run(name, func(t *testing.T) {
			url, ip, ports := localSTUN(t)
			t.Setenv("LRC_UDP_INTERFACE", "signal")
			helper, err := newConnection(url, retry)
			if err != nil {
				t.Fatal(err)
			}
			defer helper.Close()
			var settings webrtc.SettingEngine
			settings.SetIPFilter(ip.Equal)
			browser, err := webrtc.NewAPI(webrtc.WithSettingEngine(settings)).NewPeerConnection(webrtc.Configuration{})
			if err != nil {
				t.Fatal(err)
			}
			defer browser.Close()
			dc, err := browser.CreateDataChannel("lrc-v1", nil)
			if err != nil {
				t.Fatal(err)
			}
			open := make(chan struct{})
			dc.OnOpen(func() { close(open) })
			offer, err := browser.CreateOffer(nil)
			if err != nil {
				t.Fatal(err)
			}
			if err := browser.SetLocalDescription(offer); err != nil {
				t.Fatal(err)
			}
			// No remote candidates yet. This prevents the helper from
			// discovering a working host path before the browser probes.
			stripped, _ := splitCandidates(offer.SDP)
			sdp := answer(context.Background(), helper, stripped)
			base, candidates := splitCandidates(sdp)
			seen := make(map[int]bool)
			for len(ports) > 0 {
				seen[<-ports] = true
			}
			if len(seen) != want {
				t.Fatalf("STUN received %d distinct source ports, want %d", len(seen), want)
			}
			var host bool
			mapped := make(map[int]bool)
			for _, c := range candidates {
				candidate, err := ice.UnmarshalCandidate(strings.TrimPrefix(c.Candidate, "candidate:"))
				if err != nil {
					t.Fatal(err)
				}
				if candidate.Component() != 1 {
					continue
				}
				if candidate.Type() == ice.CandidateTypeHost {
					host = true
					continue
				}
				port := candidate.Port()
				if candidate.Type() != ice.CandidateTypeServerReflexive || !seen[port] || mapped[port] {
					t.Fatal("unexpected or duplicate STUN mapping in answer")
				}
				mapped[port] = true
				base += "a=" + c.Candidate + "\r\n"
			}
			if !host || len(mapped) != want {
				t.Fatal("missing host candidate or STUN mapping")
			}
			// Expose only the mapped addresses to one browser PC. A faster
			// host path can still be discovered and nominated through ICE.
			if err := browser.SetRemoteDescription(webrtc.SessionDescription{
				Type: webrtc.SDPTypeAnswer, SDP: base,
			}); err != nil {
				t.Fatal(err)
			}
			select {
			case <-open:
			case <-time.After(4 * time.Second):
				t.Fatal("mapped UDP socket did not establish a data channel")
			}
			stats := helper.GetStats()
			for _, st := range stats {
				if pair, ok := st.(webrtc.ICECandidatePairStats); ok && pair.ResponsesReceived > 0 && pair.RequestsReceived > 0 {
					local := stats[pair.LocalCandidateID].(webrtc.ICECandidateStats)
					if local.CandidateType == webrtc.ICECandidateTypeSrflx {
						delete(mapped, int(local.Port))
					}
				}
			}
			if len(mapped) > 0 {
				t.Fatalf("%d STUN sockets did not exchange ICE checks in both directions", len(mapped))
			}
		})
	}
}
