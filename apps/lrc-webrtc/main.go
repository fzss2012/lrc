// lrc-webrtc is a child of an authenticated desktop panel. Its only TCP
// destination for desktop traffic is the panel's local managed host.
package main

import (
	"bufio"
	"context"
	"encoding/hex"
	"encoding/json"
	"errors"
	"io"
	"log"
	"net/http"
	"net/netip"
	"net/url"
	"os"
	"strings"
	"time"
)

type config struct {
	Directory string `json:"directory"`
	Token     string `json:"token"`
	Local     string `json:"local"`
	STUN      string `json:"stun"`
}

type request struct {
	Session string `json:"session"`
	Offer   string `json:"offer"`
	Retry   bool   `json:"retry"`
}

func (r request) fields() url.Values {
	v := url.Values{"session": {r.Session}}
	if r.Retry {
		v.Set("retry", "1")
	}
	return v
}

func hexString(s string, size int) bool {
	if len(s) != size {
		return false
	}
	_, err := hex.DecodeString(s)
	return err == nil
}

func (c config) valid() bool {
	origin, err := url.Parse(c.Directory)
	if err != nil || origin.Scheme != "https" || origin.Hostname() == "" || origin.User != nil ||
		c.Directory != "https://"+origin.Host || !hexString(c.Token, 64) {
		return false
	}
	local, err := netip.ParseAddrPort(c.Local)
	if err != nil || !local.Addr().IsLoopback() || local.Port() == 0 {
		return false
	}
	if c.STUN == "" {
		return true
	}
	addr, err := netip.ParseAddrPort(strings.TrimPrefix(c.STUN, "stun:"))
	return strings.HasPrefix(c.STUN, "stun:") && err == nil && addr.Addr().Is4() && addr.Port() != 0
}

type peer struct {
	config
	client *http.Client
}

func newPeer(c config) *peer {
	return &peer{c, &http.Client{
		CheckRedirect: func(*http.Request, []*http.Request) error { return http.ErrUseLastResponse },
		Timeout:       23 * time.Second,
	}}
}

func (p *peer) post(ctx context.Context, action string, fields url.Values) (string, error) {
	if action != "rtcwait" {
		var cancel context.CancelFunc
		ctx, cancel = context.WithTimeout(ctx, 3*time.Second)
		defer cancel()
	}
	fields.Set("token", p.Token)
	req, err := http.NewRequestWithContext(ctx, http.MethodPost, p.Directory+"/v1/"+action, strings.NewReader(fields.Encode()))
	if err != nil {
		return "", err
	}
	req.Header.Set("Content-Type", "application/x-www-form-urlencoded")
	resp, err := p.client.Do(req)
	if err != nil {
		return "", err
	}
	defer resp.Body.Close()
	if resp.StatusCode != http.StatusOK {
		return "", errors.New("directory rejected request")
	}
	const maxReply = 64 << 10
	data, err := io.ReadAll(io.LimitReader(resp.Body, maxReply+1))
	if err != nil || len(data) > maxReply {
		return "", errors.New("invalid directory response")
	}
	return string(data), nil
}

func (p *peer) run(ctx context.Context) {
	defer p.client.CloseIdleConnections()
	var lastStatus string
	for ctx.Err() == nil {
		body, err := p.post(ctx, "rtcwait", url.Values{"can_retry": {"1"}})
		if ctx.Err() != nil {
			return
		}
		status := "WebRTC signaling ready"
		if err != nil {
			status = "WebRTC signaling unavailable; retrying"
		}
		if status != lastStatus {
			log.Print(status)
			lastStatus = status
		}
		if err == nil && body == "" {
			continue
		}
		var r request
		if err == nil && json.Unmarshal([]byte(body), &r) == nil && hexString(r.Session, 32) {
			p.serve(ctx, r)
			continue
		}
		// A legacy directory, invalid token or outage must not cause a fast loop.
		select {
		case <-ctx.Done():
			return
		case <-time.After(3 * time.Second):
		}
	}
}

func main() {
	// Never put the directory token on the command line or in logs. The panel
	// holds the pipe open only while this machine may accept incoming sessions.
	stdin := bufio.NewReaderSize(os.Stdin, 4096)
	line, err := stdin.ReadSlice('\n')
	var c config
	if err != nil || json.Unmarshal(line, &c) != nil || !c.valid() {
		log.Fatal("invalid panel configuration")
	}
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	go func() {
		_, _ = io.Copy(io.Discard, stdin)
		cancel()
	}()
	newPeer(c).run(ctx)
}
