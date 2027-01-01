package main

import (
	"bytes"
	"context"
	"encoding/json"
	"io"
	"net"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
	"time"

	"github.com/pion/webrtc/v4"
)

func TestControllerWireLimits(t *testing.T) {
	for _, data := range [][]byte{{}, {1}, {5}, {7}, {0x20, 5}, {0x20, 0}, {0x37, 1, 1, 0, 0, 0, 255}, {0x08}, {0x30, 0}} {
		if control(data) {
			t.Fatalf("invalid input accepted: %x", data)
		}
	}
	host, reader := net.Pipe()
	defer reader.Close()
	reader.SetReadDeadline(time.Now().Add(time.Second))
	full := frame([]byte{0x30})
	go func() {
		defer host.Close()
		input := &browserStream{ctx: context.Background(), current: bytes.Join([][]byte{full, frame([]byte{1}), full}, nil)}
		input.authenticated.Store(true)
		forwardControls(host, input, nil, nil)
	}()
	forwarded, err := io.ReadAll(reader)
	if err != nil || !bytes.Equal(forwarded, full) {
		t.Fatal("unexpected data after rejected frame")
	}
}

func TestFreshICERequiresNewResponseOnSamePair(t *testing.T) {
	now := time.Now()
	previous := webrtc.ICECandidatePairStats{
		ID: "selected", Timestamp: webrtc.StatsTimestamp(now.Add(-2 * time.Second).UnixMilli()),
		ResponsesReceived: 5,
	}
	current := previous
	current.RequestsSent++
	if freshICE(previous, current, now) {
		t.Fatal("outgoing checks alone must not keep a session alive")
	}
	current.ResponsesReceived++
	if !freshICE(previous, current, now) {
		t.Fatal("new ICE response ignored")
	}
	if freshICE(previous, current, now.Add(2*time.Second)) {
		t.Fatal("response since a stale sample accepted")
	}
	current.ID = "different"
	if freshICE(previous, current, now) {
		t.Fatal("response on another candidate pair accepted")
	}
}

func TestHeartbeatOnlyBetweenAuthenticatedControls(t *testing.T) {
	for _, name := range []string{"unauthenticated", "idle", "browser-pinging"} {
		t.Run(name, func(t *testing.T) {
			ctx, cancel := context.WithTimeout(context.Background(), time.Second)
			defer cancel()
			host, reader := net.Pipe()
			defer reader.Close()
			reader.SetReadDeadline(time.Now().Add(time.Second))
			control := frame([]byte{0x30})
			if name == "browser-pinging" {
				control = frame([]byte{0x40, 1, 2, 3, 4, 5, 6, 7, 8})
			}
			// A tick is already due while the frame header is incomplete.
			in := &browserStream{ctx: ctx, current: control[:2], packets: make(chan []byte, 1)}
			in.packets <- control[2:]
			in.authenticated.Store(name != "unauthenticated")
			ticks := make(chan time.Time, 3)
			for range cap(ticks) {
				ticks <- time.Now()
			}
			go func() {
				defer host.Close()
				var samples int
				forwardControls(host, in, ticks, func() bool {
					samples++
					if samples == 3 {
						cancel() // Cancellation during the sample must prevent a write.
					}
					return samples != 1
				})
			}()
			got, err := io.ReadAll(reader)
			want := control
			switch name {
			case "unauthenticated":
				want = nil
			case "idle":
				want = append(want, frame([]byte{0x40, 0, 0, 0, 0, 0, 0, 0, 0})...)
			}
			if err != nil || !bytes.Equal(got, want) {
				t.Fatalf("unexpected control stream %x, err=%v", got, err)
			}
		})
	}
}

func TestSlowHostDoesNotBlockDataChannelClose(t *testing.T) {
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	s := browserStream{ctx: ctx, packets: make(chan []byte, 1)}
	msg := webrtc.DataChannelMessage{Data: []byte{1}}
	if s.push(msg) {
		t.Fatal("pre-auth control accepted")
	}
	s.authenticated.Store(true)
	if !s.push(msg) || s.push(msg) {
		t.Fatal("receive queue not bounded")
	}
	cancel()
	if _, err := s.Read(make([]byte, 4)); err == nil {
		t.Fatal("delivered a stale packet")
	}
}

func TestPanelInput(t *testing.T) {
	base := config{Directory: "https://example.invalid", Token: strings.Repeat("a", 64), Local: "127.0.0.1:7800", STUN: "stun:192.0.2.1:7801"}
	if !base.valid() {
		t.Fatal("valid panel config rejected")
	}
	for _, local := range []string{"192.0.2.1:7800", "localhost:7800", "127.0.0.1:0", "[::]:7800"} {
		c := base
		c.Local = local
		if c.valid() {
			t.Fatal("only loopback numeric addresses are allowed")
		}
	}
	for _, origin := range []string{"http://example.org", "https://name:pass@example.org", "https://example.org/extra", "https://example.org?x=1"} {
		c := base
		c.Directory = origin
		if c.valid() {
			t.Fatal("invalid origin accepted")
		}
	}
	c := base
	c.STUN = "turn:192.0.2.1:7801"
	if c.valid() {
		t.Fatal("relay candidate server accepted")
	}
	if iface := preferredInterface("signal", "stun:127.0.0.1:7801"); iface == nil || iface.Flags&net.FlagLoopback == 0 {
		t.Fatal("signal route")
	}
	if preferredInterface("index:0", "") != nil {
		t.Fatal("invalid interface index")
	}
}

// No Internet servers or real desktops. Exercise candidate selection,
// authenticated local TCP, SCTP framing, cleanup and a denied claim.
func TestDirect(t *testing.T) {
	for _, allowed := range []bool{true, false} {
		name := "accepted"
		if !allowed {
			name = "cancelled"
		}
		t.Run(name, func(t *testing.T) { exercise(t, allowed, false) })
		t.Run(name+"/browser-first", func(t *testing.T) { exercise(t, allowed, true) })
	}
}

func exercise(t *testing.T, allowed, retry bool) {
	browser, err := newConnection("", false)
	if err != nil {
		t.Fatal(err)
	}
	defer browser.Close()
	dc, err := browser.CreateDataChannel("lrc-v1", nil)
	if err != nil {
		t.Fatal(err)
	}
	received := make(chan webrtc.DataChannelMessage, 128)
	dc.OnMessage(func(msg webrtc.DataChannelMessage) { received <- msg })
	offer, err := browser.CreateOffer(nil)
	if err != nil {
		t.Fatal(err)
	}
	gathered := webrtc.GatheringCompletePromise(browser)
	if err = browser.SetLocalDescription(offer); err != nil {
		t.Fatal(err)
	}
	<-gathered
	offer = *browser.LocalDescription()
	if !strings.Contains(offer.SDP, "a=candidate:") {
		t.Skip("no active local network interface")
	}
	if !validOffer(offer.SDP) || validOffer(strings.Replace(offer.SDP, "typ host", "typ relay", 1)) || validOffer(strings.Replace(offer.SDP, "m=application", "m=video", 1)) {
		t.Fatal("SDP validation")
	}
	local, err := net.ListenTCP("tcp4", &net.TCPAddr{IP: net.IPv4(127, 0, 0, 1)})
	if err != nil {
		t.Fatal(err)
	}
	defer local.Close()
	local.SetDeadline(time.Now().Add(5 * time.Second))
	token, session, key := strings.Repeat("a", 64), strings.Repeat("b", 32), strings.Repeat("c", 64)
	claim := make(chan struct{}, 1)
	directory := httptest.NewTLSServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if (r.PostFormValue("retry") == "1") != retry {
			t.Error("incorrect negotiation generation")
		}
		if r.Method != "POST" || r.PostFormValue("token") != token || r.PostFormValue("session") != session {
			t.Error("incorrect directory scope")
			w.WriteHeader(403)
			return
		}
		switch r.URL.Path {
		case "/v1/rtcanswer":
			if err := browser.SetRemoteDescription(webrtc.SessionDescription{Type: webrtc.SDPTypeAnswer, SDP: r.FormValue("answer")}); err != nil {
				t.Error(err)
			}
		case "/v1/rtcclaim":
			claim <- struct{}{}
			if allowed {
				io.WriteString(w, key)
			} else {
				w.WriteHeader(409)
			}
		default:
			t.Error("unexpected directory action")
		}
	}))
	defer directory.Close()
	p := newPeer(config{Directory: directory.URL, Token: token, Local: local.Addr().String()})
	p.client.Transport = directory.Client().Transport
	ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
	defer cancel()
	done := make(chan struct{})
	go func() { defer close(done); p.serve(ctx, request{Session: session, Offer: offer.SDP, Retry: retry}) }()
	select {
	case <-claim:
	case <-time.After(5 * time.Second):
		t.Fatal("no claim after ICE")
	}
	if !allowed {
		select {
		case <-done:
		case <-time.After(2 * time.Second):
			t.Fatal("peer leaked after rejected claim")
		}
		local.SetDeadline(time.Now().Add(80 * time.Millisecond))
		if c, err := local.Accept(); err == nil {
			c.Close()
			t.Fatal("cancelled attempt opened host TCP")
		}
		return
	}
	host, err := local.Accept()
	if err != nil {
		t.Fatal(err)
	}
	defer host.Close()
	host.SetDeadline(time.Now().Add(5 * time.Second))
	hello, err := readFrame(host, 36)
	if err != nil || len(hello) != 36 || hello[0] != 5 || hello[35] != 2 || !bytes.Equal(hello[3:19], bytes.Repeat([]byte{0xbb}, 16)) {
		t.Fatal("wrong TCP session hello")
	}
	server := make([]byte, 29)
	server[0] = 2
	server[1] = 1
	le.PutUint32(server[3:], 640)
	le.PutUint32(server[7:], 480)
	host.Write(frame(server))
	host.Write(frame(append([]byte{6}, proof(key, "host", hello, server)...)))
	reply, err := readFrame(host, 33)
	if err != nil || !bytes.Equal(reply, append([]byte{3}, proof(key, "controller", hello, server)...)) {
		t.Fatal("missing controller proof")
	}
	host.Write(frame([]byte{4, 1, 0}))
	next := func() webrtc.DataChannelMessage {
		select {
		case msg := <-received:
			return msg
		case <-ctx.Done():
			t.Fatal("data timeout")
			return webrtc.DataChannelMessage{}
		}
	}
	status := next()
	var details map[string]any
	if !status.IsString || json.Unmarshal(status.Data, &details) != nil || details["path"] != "webrtc" || details["width"] != 640.0 {
		t.Fatal("wrong greeting")
	}
	if !bytes.Equal(next().Data, frame([]byte{4, 1, 0})) {
		t.Fatal("auth response")
	}
	if !retry {
		// No JS traffic on an otherwise live connection. The native
		// browser peer still answers Pion's consent checks.
		ping, err := readFrame(host, 9)
		if err != nil || !bytes.Equal(ping, []byte{0x40, 0, 0, 0, 0, 0, 0, 0, 0}) {
			t.Fatal("missing heartbeat for idle browser")
		}
		ping[0] = 0x41
		if _, err := host.Write(frame(ping)); err != nil {
			t.Fatal(err)
		}
		if !bytes.Equal(next().Data, frame(ping)) {
			t.Fatal("heartbeat Pong omitted from browser byte stream")
		}
	}
	clipboard := make([]byte, 70006)
	clipboard[0] = 0x37
	le.PutUint32(clipboard[2:], 70000)
	for pending := frame(clipboard); len(pending) > 0; {
		n := min(8192, len(pending))
		if err := dc.Send(pending[:n]); err != nil {
			t.Fatal(err)
		}
		pending = pending[n:]
	}
	if data, err := readFrame(host, maxControl); err != nil || !bytes.Equal(data, clipboard) {
		t.Fatal("multipart clipboard")
	}
	video := frame(bytes.Repeat([]byte{0x10}, 1024*1024))
	if _, err = host.Write(video); err != nil {
		t.Fatal(err)
	}
	host.Write(frame([]byte{7}))
	var buf bytes.Buffer
	for buf.Len() < len(video) {
		msg := next()
		if msg.IsString || len(msg.Data) > chunkSize {
			t.Fatal("invalid chunk")
		}
		buf.Write(msg.Data)
	}
	if !bytes.Equal(buf.Bytes(), video) {
		t.Fatal("video mismatch")
	}
	if !bytes.Equal(next().Data, frame([]byte{7})) {
		t.Fatal("lost session end")
	}
	select {
	case <-done:
	case <-ctx.Done():
		t.Fatal("session did not terminate")
	}
}

func TestDoNotSendProofToUnverifiedHost(t *testing.T) {
	client, host := net.Pipe()
	defer host.Close()
	host.SetDeadline(time.Now().Add(time.Second))
	rejected := make(chan bool, 1)
	go func() {
		defer client.Close()
		_, err := authenticate(client, strings.Repeat("0", 32), strings.Repeat("c", 64))
		rejected <- err != nil
	}()
	if _, err := readFrame(host, 36); err != nil {
		t.Fatal(err)
	}
	server := make([]byte, 29)
	server[0], server[1], server[3], server[7] = 2, 1, 1, 1
	host.Write(frame(server))
	forged := make([]byte, 33)
	forged[0] = 6
	host.Write(frame(forged))
	if _, err := host.Read(make([]byte, 1)); err != io.EOF || !<-rejected {
		t.Fatal("unverified host received controller proof")
	}
}

func TestDirectoryDoesNotFollowRedirect(t *testing.T) {
	server := httptest.NewTLSServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path != "/v1/rtcwait" {
			t.Error("followed directory credential redirect")
			return
		}
		http.Redirect(w, r, "/other", http.StatusTemporaryRedirect)
	}))
	defer server.Close()
	p := newPeer(config{Directory: server.URL, Token: strings.Repeat("d", 64)})
	p.client.Transport = server.Client().Transport
	defer p.client.CloseIdleConnections()
	if _, err := p.post(context.Background(), "rtcwait", map[string][]string{}); err == nil {
		t.Fatal("redirect accepted")
	}
}
