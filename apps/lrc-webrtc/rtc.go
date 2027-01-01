package main

import (
	"context"
	"io"
	"log"
	"net"
	"strings"
	"sync/atomic"
	"time"

	"github.com/pion/ice/v4"
	"github.com/pion/logging"
	"github.com/pion/sdp/v3"
	"github.com/pion/webrtc/v4"
)

func validOffer(raw string) bool {
	var offer sdp.SessionDescription
	if len(raw) > 16384 || offer.Unmarshal([]byte(raw)) != nil || len(offer.MediaDescriptions) != 1 {
		return false
	}
	media := offer.MediaDescriptions[0]
	m := media.MediaName
	if m.Media != "application" || strings.Join(m.Protos, "/") != "UDP/DTLS/SCTP" ||
		len(m.Formats) != 1 || m.Formats[0] != "webrtc-datachannel" {
		return false
	}
	candidates := 0
	for _, a := range media.Attributes {
		if a.Key != "candidate" {
			continue
		}
		c, err := ice.UnmarshalCandidate(a.Value)
		candidates++
		if err != nil || candidates > 64 || c.Type() == ice.CandidateTypeRelay {
			return false
		}
	}
	return true
}

func newConnection(stun string, retry bool) (*webrtc.PeerConnection, error) {
	var s webrtc.SettingEngine
	// Never log SDP, candidate addresses or credentials from malformed offers.
	s.LoggerFactory = &logging.DefaultLoggerFactory{Writer: io.Discard}
	s.SetICEMulticastDNSMode(ice.MulticastDNSModeQueryOnly)
	s.SetSTUNGatherTimeout(1500 * time.Millisecond)
	// Keep connectivity checks running for the full negotiation budget.
	s.SetICEMaxBindingRequests(26)
	s.SetICETimeouts(4*time.Second, 4*time.Second, time.Second)
	s.SetSCTPMaxMessageSize(chunkSize)
	singleIPv4 := configureNetwork(&s, stun)
	var cfg webrtc.Configuration
	if stun != "" {
		urls := []string{stun}
		if retry && singleIPv4 {
			// Pion ICE v4 opens a distinct UDP socket for each URL and
			// keeps it for connectivity checks. Reuse the one configured
			// IPv4 server so only its actual mappings are advertised.
			urls = append(urls, stun, stun)
		}
		cfg.ICEServers = []webrtc.ICEServer{{URLs: urls}}
	}
	return webrtc.NewAPI(webrtc.WithSettingEngine(s)).NewPeerConnection(cfg)
}

// The first attempt lets this host send checks as soon as it has the offer.
// On retry, give the browser the first opportunity to open its NAT mapping.
// Only defer delivery of validated candidates, keeping the DTLS identity and
// ICE credentials from the fresh offer unchanged.
func splitCandidates(offer string) (string, []webrtc.ICECandidateInit) {
	var kept []string
	var candidates []webrtc.ICECandidateInit
	for _, raw := range strings.Split(offer, "\n") {
		line := strings.TrimSuffix(raw, "\r")
		if strings.HasPrefix(line, "a=candidate:") {
			candidates = append(candidates, webrtc.ICECandidateInit{Candidate: line[2:]})
		} else if line != "a=end-of-candidates" {
			kept = append(kept, line)
		}
	}
	return strings.Join(kept, "\r\n"), candidates
}

func answer(ctx context.Context, pc *webrtc.PeerConnection, offer string) string {
	if !validOffer(offer) {
		return ""
	}
	if err := pc.SetRemoteDescription(webrtc.SessionDescription{Type: webrtc.SDPTypeOffer, SDP: offer}); err != nil {
		return ""
	}
	local, err := pc.CreateAnswer(nil)
	if err != nil {
		return ""
	}
	gathered := webrtc.GatheringCompletePromise(pc)
	if err := pc.SetLocalDescription(local); err != nil {
		return ""
	}
	select {
	case <-ctx.Done():
		return ""
	case <-gathered:
	case <-time.After(1700 * time.Millisecond):
	}
	if desc := pc.LocalDescription(); desc != nil && strings.Contains(desc.SDP, "a=candidate:") {
		return desc.SDP
	}
	return ""
}

// Never block the Pion read loop on local TCP. It also dispatches OnClose.
// Use a per-session bound of 64 * 16 KiB and cancel rather than silently
// dropping bytes from the middle of a length-prefixed message.
type browserStream struct {
	ctx           context.Context
	packets       chan []byte
	current       []byte
	authenticated atomic.Bool
}

func (in *browserStream) Read(out []byte) (int, error) {
	if in.ctx.Err() != nil {
		return 0, in.ctx.Err()
	}
	if len(in.current) == 0 {
		select {
		case <-in.ctx.Done():
			return 0, in.ctx.Err()
		case in.current = <-in.packets:
		}
	}
	n := copy(out, in.current)
	in.current = in.current[n:]
	return n, nil
}

func (in *browserStream) push(msg webrtc.DataChannelMessage) bool {
	if msg.IsString || len(msg.Data) == 0 || len(msg.Data) > chunkSize || !in.authenticated.Load() || in.ctx.Err() != nil {
		return false
	}
	select {
	case in.packets <- msg.Data:
		return true
	default:
		return false
	}
}

func (in *browserStream) listen(pc *webrtc.PeerConnection, cancel context.CancelFunc) <-chan *webrtc.DataChannel {
	ready := make(chan *webrtc.DataChannel, 1)
	var claimedChannel atomic.Bool
	pc.OnConnectionStateChange(func(state webrtc.PeerConnectionState) {
		if state == webrtc.PeerConnectionStateFailed || state == webrtc.PeerConnectionStateClosed {
			cancel()
		}
	})
	pc.OnDataChannel(func(dc *webrtc.DataChannel) {
		if !claimedChannel.CompareAndSwap(false, true) || dc.Label() != "lrc-v1" || !dc.Ordered() ||
			dc.MaxRetransmits() != nil || dc.MaxPacketLifeTime() != nil {
			cancel()
			return
		}
		dc.OnError(func(error) { cancel() })
		dc.OnClose(cancel)
		dc.OnMessage(func(msg webrtc.DataChannelMessage) {
			if !in.push(msg) {
				cancel()
			}
		})
		dc.OnOpen(func() { ready <- dc })
	})
	return ready
}

func logTimeout(pc *webrtc.PeerConnection, retry bool) {
	var sent, received, responses uint64
	var pairs int
	for _, stat := range pc.GetStats() {
		if pair, ok := stat.(webrtc.ICECandidatePairStats); ok {
			pairs++
			sent += pair.RequestsSent
			received += pair.RequestsReceived
			responses += pair.ResponsesReceived
		}
	}
	log.Printf("WebRTC timeout retry=%t ice=%s dtls=%s pairs=%d checks_sent=%d checks_received=%d responses=%d",
		retry, pc.ICEConnectionState(), pc.SCTP().Transport().State(), pairs, sent, received, responses)
}

// The selected-pair report provides a cumulative STUN response count, not
// the last response time. Require a new response on the same pair since a
// recent sample. A stale "connected" state alone must not keep a host busy.
func freshICE(previous, current webrtc.ICECandidatePairStats, now time.Time) bool {
	age := now.Sub(previous.Timestamp.Time())
	return previous.ID != "" && previous.ID == current.ID &&
		current.ResponsesReceived > previous.ResponsesReceived && age >= 0 && age <= 3*time.Second
}

func iceProbe(pc *webrtc.PeerConnection, dc *webrtc.DataChannel) func() bool {
	ice := pc.SCTP().Transport().ICETransport()
	last, _ := ice.GetSelectedCandidatePairStats()
	return func() bool {
		previous := last
		var ok bool
		last, ok = ice.GetSelectedCandidatePairStats()
		return ok && pc.ConnectionState() == webrtc.PeerConnectionStateConnected &&
			dc.ReadyState() == webrtc.DataChannelStateOpen && freshICE(previous, last, time.Now())
	}
}

func (p *peer) serve(parent context.Context, r request) {
	ctx, cancel := context.WithCancel(parent)
	postAnswer := func(sdp string) error {
		fields := r.fields()
		fields.Set("answer", sdp)
		_, err := p.post(parent, "rtcanswer", fields)
		return err
	}
	pc, err := newConnection(p.STUN, r.Retry)
	if err != nil {
		cancel()
		_ = postAnswer("")
		return
	}
	defer pc.Close()
	defer cancel()
	input := &browserStream{ctx: ctx, packets: make(chan []byte, 64)}
	ready := input.listen(pc, cancel)
	offer := r.Offer
	var delayed []webrtc.ICECandidateInit
	if r.Retry {
		if !validOffer(offer) {
			_ = postAnswer("")
			return
		}
		offer, delayed = splitCandidates(offer)
	}
	sdpAnswer := answer(ctx, pc, offer)
	if err = postAnswer(sdpAnswer); err != nil || sdpAnswer == "" {
		log.Print("WebRTC offer rejected or answer unavailable")
		return
	}
	if r.Retry {
		select {
		case <-ctx.Done():
			return
		case <-time.After(350 * time.Millisecond):
		}
		for _, candidate := range delayed {
			if err := pc.AddICECandidate(candidate); err != nil {
				log.Print("WebRTC deferred candidate rejected")
			}
		}
	}
	// Release a failed first attempt before the browser retries at 4.5s.
	// A connected ICE path may still be completing DTLS and SCTP.
	wait := 4100 * time.Millisecond
	if r.Retry {
		wait = 4500 * time.Millisecond
	}
	var dc *webrtc.DataChannel
	select {
	case dc = <-ready:
	case <-ctx.Done():
		return
	case <-time.After(wait):
		if state := pc.ICEConnectionState(); state != webrtc.ICEConnectionStateConnected && state != webrtc.ICEConnectionStateCompleted {
			logTimeout(pc, r.Retry)
			return
		}
		select {
		case dc = <-ready:
		case <-ctx.Done():
			return
		case <-time.After(6200*time.Millisecond - wait):
			logTimeout(pc, r.Retry)
			return
		}
	}
	pair, err := pc.SCTP().Transport().ICETransport().GetSelectedCandidatePair()
	if err != nil || pair == nil || pair.Local.Typ == webrtc.ICECandidateTypeRelay || pair.Remote.Typ == webrtc.ICECandidateTypeRelay {
		return
	}
	log.Printf("WebRTC direct ICE %s / %s retry=%t", pair.Local.Typ, pair.Remote.Typ, r.Retry)
	secret, err := p.post(ctx, "rtcclaim", r.fields())
	if err != nil || !hexString(secret, 64) || ctx.Err() != nil {
		log.Print("WebRTC claim expired or cancelled")
		return
	}
	dialer := net.Dialer{Timeout: time.Second}
	host, err := dialer.DialContext(ctx, "tcp", p.Local)
	if err != nil {
		log.Print("WebRTC local managed host unavailable")
		return
	}
	defer host.Close()
	stop := context.AfterFunc(ctx, func() { host.Close() })
	defer stop()
	status, err := authenticate(host, r.Session, secret)
	if err != nil {
		log.Print("WebRTC managed host did not authenticate")
		return
	}
	input.authenticated.Store(true)
	if dc.SendText(status) != nil || dc.Send(frame([]byte{4, 1, 0})) != nil {
		return
	}
	log.Print("WebRTC managed session connected")
	go func() {
		defer cancel()
		tick := time.NewTicker(2 * time.Second)
		defer tick.Stop()
		forwardControls(host, input, tick.C, iceProbe(pc, dc))
	}()
	sendDesktop(ctx, dc, host)
	log.Print("WebRTC managed session ended")
}

// Split the length-prefixed stream for SCTP. Limit queued data so the TCP
// sender sees backpressure instead of accumulating stale video in the helper.
func sendDesktop(ctx context.Context, dc *webrtc.DataChannel, host net.Conn) {
	low := make(chan struct{}, 1)
	dc.SetBufferedAmountLowThreshold(256 << 10)
	dc.OnBufferedAmountLow(func() {
		select {
		case low <- struct{}{}:
		default:
		}
	})
	buf := make([]byte, chunkSize)
	for ctx.Err() == nil {
		// On a static desktop the host replies to controller pings.
		if host.SetReadDeadline(time.Now().Add(12*time.Second)) != nil {
			return
		}
		n, err := readSize(host, maxPayload)
		if err != nil {
			return
		}
		le.PutUint32(buf, uint32(n))
		offset := 4
		for n > 0 {
			for dc.BufferedAmount() >= 512<<10 {
				select {
				case <-ctx.Done():
					return
				case <-low:
				case <-time.After(5 * time.Second):
					return
				}
			}
			size := min(n, chunkSize-offset)
			if _, err := io.ReadFull(host, buf[offset:offset+size]); err != nil {
				return
			}
			if dc.Send(buf[:offset+size]) != nil {
				return
			}
			if offset == 4 && buf[4] == 7 { // Allow SessionEnded to arrive before closing SCTP.
				deadline := time.Now().Add(time.Second)
				for dc.BufferedAmount() > 0 && ctx.Err() == nil && time.Now().Before(deadline) {
					time.Sleep(10 * time.Millisecond)
				}
				return
			}
			n -= size
			offset = 0
		}
	}
}
