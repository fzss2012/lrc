package com.example.lrcdesktop.p3c9f2a17.net

import android.util.Log
import com.example.lrcdesktop.p3c9f2a17.net.UdpWire.ACK_HDR
import com.example.lrcdesktop.p3c9f2a17.net.UdpWire.ACK_INTERVAL_MIN_MS
import com.example.lrcdesktop.p3c9f2a17.net.UdpWire.CTRL_LEN
import com.example.lrcdesktop.p3c9f2a17.net.UdpWire.DATA_HDR
import com.example.lrcdesktop.p3c9f2a17.net.UdpWire.DEAD_AFTER_MS
import com.example.lrcdesktop.p3c9f2a17.net.UdpWire.DRIVE_BATCH
import com.example.lrcdesktop.p3c9f2a17.net.UdpWire.EXTRA_NACK
import com.example.lrcdesktop.p3c9f2a17.net.UdpWire.FLUSH_BURST
import com.example.lrcdesktop.p3c9f2a17.net.UdpWire.MAX_FRAGS
import com.example.lrcdesktop.p3c9f2a17.net.UdpWire.MAX_INFLIGHT_BYTES
import com.example.lrcdesktop.p3c9f2a17.net.UdpWire.MAX_INFLIGHT_MSGS
import com.example.lrcdesktop.p3c9f2a17.net.UdpWire.MAX_MESSAGE
import com.example.lrcdesktop.p3c9f2a17.net.UdpWire.MAX_NACK
import com.example.lrcdesktop.p3c9f2a17.net.UdpWire.MAX_RTO_MS
import com.example.lrcdesktop.p3c9f2a17.net.UdpWire.MIN_RTO_MS
import com.example.lrcdesktop.p3c9f2a17.net.UdpWire.MTU_PAYLOAD
import com.example.lrcdesktop.p3c9f2a17.net.UdpWire.NACK_INTERVAL_MIN_MS
import com.example.lrcdesktop.p3c9f2a17.net.UdpWire.NACK_STALE_MS
import com.example.lrcdesktop.p3c9f2a17.net.UdpWire.OUT_QUEUE_MAX
import com.example.lrcdesktop.p3c9f2a17.net.UdpWire.PING_IDLE_MS
import com.example.lrcdesktop.p3c9f2a17.net.UdpWire.PUMP_BATCH
import com.example.lrcdesktop.p3c9f2a17.net.UdpWire.RTO_BURST
import com.example.lrcdesktop.p3c9f2a17.net.UdpWire.SOCKET_BUFFER
import com.example.lrcdesktop.p3c9f2a17.net.UdpWire.TYPE_DATA
import com.example.lrcdesktop.p3c9f2a17.net.UdpWire.TYPE_PING
import com.example.lrcdesktop.p3c9f2a17.net.UdpWire.TYPE_PONG
import com.example.lrcdesktop.p3c9f2a17.net.UdpWire.fragCount
import com.example.lrcdesktop.p3c9f2a17.net.UdpWire.readU16
import com.example.lrcdesktop.p3c9f2a17.net.UdpWire.readU32
import com.example.lrcdesktop.p3c9f2a17.net.UdpWire.seqLt
import java.net.InetSocketAddress
import java.nio.ByteBuffer
import java.nio.channels.ClosedSelectorException
import java.nio.channels.DatagramChannel
import java.nio.channels.Selector
import java.nio.channels.SelectionKey
import java.util.ArrayDeque
import java.util.LinkedHashMap
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.TimeUnit

/**
 * 可靠有序 UDP 传输（P2P 传输层规范 §5/§6，逐函数对齐 D:\lrc\crates\lrc-udp）。
 *
 * 线程模型：构造后启动一条 `udp-driver` 线程负责收包、ACK/NACK、RTO、保活；
 * [sendMessage] 线程安全（UI 线程发输入、驱动线程发 ACK 会并发），内部一把锁保护发送队列。
 * 完整消息投递到 [LinkedBlockingQueue] 由会话线程通过 [readMessage] 取走。
 *
 * @param channel 已绑定、未注册 selector 的 DatagramChannel（构造后会设为非阻塞）
 * @param peer 打洞得到的对端地址（relay 模式下仅用于日志）
 * @param relay 非空即 **relay 转发模式**：所有包发给 relay 并加 0x10 信封，
 *   入站剥掉 0x90 信封再当普通包处理。打洞失败时由 [PathSelector] 选择。
 */
class UdpLink(
    private val channel: DatagramChannel,
    private val peer: InetSocketAddress,
    private val deadAfterMs: Long = DEAD_AFTER_MS.toLong(),
    private val relay: InetSocketAddress? = null,
) : Link {
    override val path: Path = if (relay != null) Path.RELAY_UDP else Path.DIRECT_UDP

    private val lock = Any()
    private val selector: Selector = Selector.open()
    private val inbox = LinkedBlockingQueue<Any>(INBOX_MAX)
    private val connId: Int

    private val driver: Thread

    // ---- 发送侧（全部由 lock 保护） ----
    private var nextSeq = 0
    private val unacked = LinkedHashMap<Int, SendMsg>()
    private val backlog = ArrayDeque<SendMsg>()
    private var inflightBytes = 0
    private val outQueue = ArrayDeque<ByteArray>()
    private var sentFrags = 0L
    private var retransmits = 0L

    // ---- 接收侧 ----
    private var expectSeq = 0
    private val recvMsgs = HashMap<Int, RecvMsg>()
    private val ready = ArrayDeque<ByteArray>()
    private var recvFrags = 0L
    private var nackMissing = 0L
    private var sentBytes = 0L
    private var dataBytes = 0L
    private var rtoRetrans = 0L
    private var nackRetrans = 0L
    private var acksSent = 0L
    private var nacksSent = 0L
    private var rttvarMs = 0f
    private var srttMs = 0f

    // ---- 时间 / 保活 ----
    private var lastSendAny = nowMs()
    private var lastRecvAny = nowMs()
    private var lastAckAt = -1L
    private val nackTimes = HashMap<Int, Long>()
    private var nackCursor = 0
    private var pingNonce = 0
    private var lastPingAt = nowMs()
    private var pingSentAt = -1L
    private var queueDropped = 0L

    @Volatile
    private var dead = false

    @Volatile
    private var closed = false

    private val pumpBuf: ByteBuffer = ByteBuffer.allocate(DATA_HDR + MTU_PAYLOAD + 64)

    init {
        try {
            channel.configureBlocking(false)
        } catch (e: Exception) {
            throw LinkException("UDP channel 设为非阻塞失败: " + (e.message ?: ""), e)
        }
        try {
            channel.register(selector, SelectionKey.OP_READ)
        } catch (e: Exception) {
            throw LinkException("UDP channel 注册 selector 失败: " + (e.message ?: ""), e)
        }
        tuneSocketBuffers()
        connId = ((System.nanoTime() xor (peer.port.toLong() shl 16)) and 0xffffffffL).toInt()
        driver = Thread({ driveLoop() }, "udp-driver").apply { isDaemon = true }
        driver.start()
    }

    // ------------------------------------------------------------------
    // Link
    // ------------------------------------------------------------------

    override fun sendMessage(payload: ByteArray) {
        if (payload.isEmpty()) throw IllegalArgumentException("udp: 不允许发送空消息")
        if (payload.size > MAX_MESSAGE) {
            throw IllegalArgumentException("udp: 消息 " + payload.size + " 字节超过上限 " + MAX_MESSAGE)
        }
        val fcnt = fragCount(payload.size)
        if (fcnt > MAX_FRAGS) {
            throw IllegalArgumentException("udp: 需要 " + fcnt + " 个分片，超过上限 " + MAX_FRAGS)
        }
        synchronized(lock) {
            if (closed) return
            dataBytes += payload.size
            val seq = nextSeq
            nextSeq += 1
            val frags = ArrayList<ByteArray>(fcnt)
            var off = 0
            for (i in 0 until fcnt) {
                val len = minOf(MTU_PAYLOAD, payload.size - off)
                frags.add(UdpWire.dataFragment(connId, seq, i, fcnt, payload, off, len))
                off += len
            }
            var wire = 0
            for (f in frags) wire += f.size
            val timely = outQueue.isEmpty() && backlog.isEmpty() && unacked.isEmpty()
            backlog.addLast(SendMsg(seq, frags, BooleanArray(fcnt), nowMs(), nowMs(), rtoFor(), 0, 0, timely, wire))
            // 窗口没满就立刻放出去；满了就排队等 ACK 腾窗口（send 不阻塞调用方）
            pumpBacklog()
            if (!backlog.isEmpty()) {
                // 抽一下 socket 把 ACK 收进来，避免“只发不收”的调用方把窗口堵死
                pump()
                drive()
                drainReady()
            }
            flush()
        }
    }

    override fun readMessage(timeoutMs: Int): ByteArray? {
        if (dead) throw LinkDeadException(deadMessage())
        if (closed && inbox.isEmpty()) return null
        val item: Any? = try {
            if (timeoutMs <= 0) inbox.poll() else inbox.poll(timeoutMs.toLong(), TimeUnit.MILLISECONDS)
        } catch (_: InterruptedException) {
            Thread.currentThread().interrupt()
            return null
        }
        if (item == null) {
            if (dead) throw LinkDeadException(deadMessage())
            return null
        }
        if (item === SENTINEL_DEAD) throw LinkDeadException(deadMessage())
        if (item === SENTINEL_CLOSED) return null
        return item as ByteArray
    }

    override fun stats(): LinkStats = synchronized(lock) {
        val expected = recvFrags + nackMissing
        val loss = if (expected == 0L) 0 else ((nackMissing * 1000) / expected).coerceIn(0, 1000).toInt()
        LinkStats(
            rttMs = srttMs,
            lossPermille = loss,
            retransmits = retransmits,
            inflight = unacked.size,
            pending = recvMsgs.size,
            amplification = if (dataBytes == 0L) 0.0 else sentBytes.toDouble() / dataBytes,
        )
    }

    override fun close() {
        if (closed) return
        closed = true
        try {
            channel.close()
        } catch (_: Exception) {
        }
        try {
            selector.wakeup()
        } catch (_: Exception) {
        }
        inbox.offer(SENTINEL_CLOSED)
        try {
            driver.interrupt()
        } catch (_: Exception) {
        }
        try {
            driver.join(500)
        } catch (_: InterruptedException) {
            Thread.currentThread().interrupt()
        }
    }

    // ------------------------------------------------------------------
    // 驱动线程
    // ------------------------------------------------------------------

    private fun driveLoop() {
        try {
            while (!closed) {
                var wait = 20L
                synchronized(lock) {
                    if (closed) return
                    pump()
                    drive()
                    drainReady()
                    if (dead) {
                        inbox.offer(SENTINEL_DEAD)
                        return
                    }
                    wait = nextWaitMs()
                }
                try {
                    // 注意：Selector.select(0) 是“无限阻塞”，非阻塞轮询要用 selectNow()
                    if (wait <= 0L) selector.selectNow() else selector.select(wait)
                    selector.selectedKeys().clear()
                } catch (_: ClosedSelectorException) {
                    return
                }
            }
        } catch (e: Throwable) {
            if (!closed) {
                Log.w("lrc", "udp driver 异常退出", e)
                dead = true
                inbox.offer(SENTINEL_DEAD)
            }
        } finally {
            try {
                selector.close()
            } catch (_: Exception) {
            }
        }
    }

    /** 取所有定时器里最近的截止时间，最长 20 ms；有数据待发时立即返回（不忙等空闲链路）。 */
    private fun nextWaitMs(): Long {
        if (!outQueue.isEmpty()) return 0L
        val now = nowMs()
        var wait = 20L
        if (!unacked.isEmpty()) {
            var earliest = Long.MAX_VALUE
            for (m in unacked.values) {
                val due = m.lastSent + m.rto
                if (due < earliest) earliest = due
            }
            if (earliest != Long.MAX_VALUE) wait = minOf(wait, (earliest - now).coerceAtLeast(1L))
        }
        wait = minOf(wait, (lastPingAt + PING_IDLE_MS - now).coerceAtLeast(1L))
        return wait.coerceAtLeast(1L)
    }

    // ------------------------------------------------------------------
    // 收包
    // ------------------------------------------------------------------

    private fun pump() {
        for (i in 0 until PUMP_BATCH) {
            pumpBuf.clear()
            val from: java.net.SocketAddress?
            try {
                from = channel.receive(pumpBuf)
            } catch (_: java.nio.channels.ClosedChannelException) {
                return
            } catch (e: Exception) {
                Log.d("lrc", "udp recv 失败: " + (e.message ?: ""))
                return
            }
            if (from == null) return
            val n = pumpBuf.position()
            pumpBuf.flip()
            val raw = ByteArray(n)
            pumpBuf.get(raw)
            // relay 模式：剥掉入站信封；不是 0x90 信封就当直连包（打洞探测包等）
            val inner = if (relay != null) RelayEnvelope.unwrap(raw) ?: raw else raw
            handlePacket(inner)
        }
    }

    private fun handlePacket(packet: ByteArray) {
        // 1 字节打洞探测包、残缺包都直接丢弃
        if (packet.size < UdpWire.CTRL_LEN) return
        val now = nowMs()
        lastRecvAny = now
        when (packet[0].toInt() and 0xff) {
            TYPE_DATA -> onData(packet, now)
            UdpWire.TYPE_ACK -> onAck(packet, now)
            TYPE_PING -> {
                val nonce = readU32(packet, 5)
                sendControl(TYPE_PONG, nonce)
            }
            TYPE_PONG -> {
                val nonce = readU32(packet, 5)
                if (nonce == pingNonce && pingSentAt >= 0) {
                    updateRtt(now - pingSentAt)
                    pingSentAt = -1L
                }
            }
            else -> Log.d("lrc", "udp: 未知包类型")
        }
    }

    private fun onData(p: ByteArray, now: Long) {
        if (p.size < DATA_HDR) return
        val seq = readU32(p, 5)
        val frag = readU16(p, 9)
        val fcnt = readU16(p, 11)
        val len = readU16(p, 13)
        if (fcnt == 0 || fcnt > MAX_FRAGS || frag >= fcnt || p.size < DATA_HDR + len) return
        var isNew = false
        if (!seqLt(seq, expectSeq)) {
            var entry = recvMsgs[seq]
            if (entry == null) {
                entry = RecvMsg(fcnt, now)
                recvMsgs[seq] = entry
            }
            if (frag + 1 > entry.maxFrag) entry.maxFrag = frag + 1
            if (entry.total == fcnt && entry.frags[frag] == null) {
                entry.frags[frag] = p.copyOfRange(DATA_HDR, DATA_HDR + len)
                entry.got += 1
                entry.lastSeen = now
                isNew = true
            }
        }
        // 只数“唯一的”分片：重复/迟到分片不进损失率分母
        if (isNew) recvFrags += 1
        val before = expectSeq
        deliverReady()
        // 有消息完成交付时立刻回 ACK（跳过限流），让发送端马上释放 inflight
        sendAck(expectSeq != before)
    }

    /** 按 seq 顺序把完整消息搬进 ready 队列。 */
    private fun deliverReady() {
        while (true) {
            val msg = recvMsgs[expectSeq] ?: return
            if (!msg.complete) return
            recvMsgs.remove(expectSeq)
            var total = 0
            for (f in msg.frags) total += f?.size ?: 0
            val assembled = ByteArray(total)
            var off = 0
            for (i in msg.frags.indices) {
                val part = msg.frags[i] ?: continue
                System.arraycopy(part, 0, assembled, off, part.size)
                off += part.size
            }
            ready.addLast(assembled)
            nackTimes.remove(expectSeq)
            expectSeq += 1
        }
    }

    /** 把 ready 里的完整消息挪到阻塞队列，唤醒会话线程。 */
    private fun drainReady() {
        while (true) {
            val msg = ready.pollFirst() ?: return
            if (!inbox.offer(msg)) return
        }
    }

    // ------------------------------------------------------------------
    // ACK / NACK
    // ------------------------------------------------------------------

    private fun nackInterval(): Long =
        if (srttMs > 0f) maxOf(srttMs.toLong(), NACK_INTERVAL_MIN_MS.toLong()) else NACK_INTERVAL_MIN_MS.toLong()

    private fun nackReady(msg: RecvMsg, now: Long): Boolean {
        val delay = if (srttMs > 0f) maxOf((srttMs * 1.5f).toLong(), 8L) else 100L
        return now - msg.firstSeen >= delay
    }

    /**
     * 回一个 ACK：ack/ack_bits 是消息级累积确认，NACK 清单直说“缺哪几片”。
     *
     * @param force 有消息刚好完成交付时必须立刻发（否则发送端要等一个 RTO 才释放 inflight）
     */
    private fun sendAck(force: Boolean) {
        var bits = 0
        for (i in 0 until 32) {
            val want = expectSeq + 1 + i
            val m = recvMsgs[want]
            if (m != null && m.complete) bits = bits or (1 shl (31 - i))
        }
        val now = nowMs()
        // NACK 的是阻塞交付的那条（队头），它是唯一挡住有序交付的消息；必须限流
        val nackSeq = expectSeq
        var missing: List<Int> = emptyList()
        val head = recvMsgs[nackSeq]
        if (head != null && nackReady(head, now)) missing = head.missing(now)
        if (missing.isNotEmpty()) {
            val interval = nackInterval()
            val last = nackTimes[nackSeq]
            val due = last == null || now - last >= interval
            if (due) {
                nackTimes[nackSeq] = now
                nackMissing += markNotified(nackSeq, missing)
            } else {
                missing = emptyList()
            }
        }

        // ACK 本身也限流：一个 1MB 消息有 800+ 片，每片回一个 ACK 纯属浪费
        val ackInterval = if (srttMs > 0f) maxOf((srttMs / 8f).toLong(), ACK_INTERVAL_MIN_MS.toLong()) else ACK_INTERVAL_MIN_MS.toLong()
        val ackDue = lastAckAt < 0 || now - lastAckAt >= ackInterval
        if (!force && !ackDue && missing.isEmpty()) return
        lastAckAt = now

        acksSent += 1
        nacksSent += missing.size
        emitInner(UdpWire.ackPacket(connId, expectSeq, bits, recvMsgs.size, nackSeq, missing))

        // 顺便把其它乱序消息的缺口也告诉对端（轮转几条），否则它们只能等 RTO 全量重传
        val keys = recvMsgs.entries.filter { it.key != nackSeq && !it.value.complete }.map { it.key }.sorted()
        if (keys.isEmpty()) return
        val take = minOf(keys.size, EXTRA_NACK)
        val start = if (keys.isEmpty()) 0 else nackCursor % keys.size
        val extras = ArrayList<Pair<Int, List<Int>>>(take)
        for (off in 0 until take) {
            val seq = keys[(start + off) % keys.size]
            val interval = nackInterval()
            val last = nackTimes[seq]
            val due = last == null || now - last >= interval
            if (!due) continue
            val m = recvMsgs[seq] ?: continue
            if (!nackReady(m, now)) continue
            val miss = m.missing(now)
            if (miss.isNotEmpty()) {
                nackTimes[seq] = now
                nackMissing += markNotified(seq, miss)
                acksSent += 1
                nacksSent += miss.size
                extras.add(seq to miss)
            }
        }
        nackCursor += maxOf(take, 1)
        for ((seq, miss) in extras) {
            emitInner(UdpWire.ackPacket(connId, expectSeq, bits, recvMsgs.size, seq, miss))
        }
    }

    /** 标记这些缺口已经报过，返回本次新增的缺口数（丢包统计只数唯一缺口）。 */
    private fun markNotified(seq: Int, missing: List<Int>): Long {
        val m = recvMsgs[seq] ?: return 0
        var newly = 0L
        for (f in missing) {
            if (f in m.notified.indices && !m.notified[f]) {
                m.notified[f] = true
                newly += 1
            }
        }
        return newly
    }

    private fun onAck(p: ByteArray, now: Long) {
        if (p.size < ACK_HDR) return
        val ack = readU32(p, 5)
        val bits = readU32(p, 9)
        val nackSeq = readU32(p, 15)
        val nackCnt = p[19].toInt() and 0xff

        // 1) 累积确认 + 窗口位图 → 收全的消息直接释放
        val done = ArrayList<Int>()
        for (seq in unacked.keys) {
            if (seqLt(seq, ack)) {
                done.add(seq)
            } else if (seq != ack && seqLt(seq, ack + 32)) {
                val i = (seq - ack - 1) and 0x1f
                if ((bits ushr (31 - i)) and 1 == 1) done.add(seq)
            }
        }
        for (seq in done) {
            val msg = unacked.remove(seq) ?: continue
            inflightBytes -= msg.wireBytes
            // 只有“单片 + 没排队”的消息，其 ACK 时刻才≈真实 RTT
            if (msg.retries == 0 && msg.timely && msg.frags.size == 1) {
                updateRtt(now - msg.firstSent)
            }
        }

        // 2) 分片全到齐的消息直接摘掉：它已在对端缓冲区里，只等顺序交付
        pruneFullyAcked()

        // 3) NACK 清单 → 只重传这几片
        if (nackCnt > 0 && p.size >= ACK_HDR + nackCnt * 2) {
            val frags = ArrayList<Int>(nackCnt)
            for (i in 0 until nackCnt) frags.add(readU16(p, ACK_HDR + i * 2))
            val msg = unacked[nackSeq]
            if (msg != null) {
                val resend = ArrayList<ByteArray>()
                for (f in frags) {
                    if (f < msg.frags.size && !msg.acked[f]) resend.add(msg.frags[f])
                }
                if (resend.isNotEmpty()) {
                    // 补洞算一次“发送”，RTO 从这个点重新计时
                    msg.lastSent = now
                    retransmits += resend.size
                    nackRetrans += resend.size
                    for (d in resend) emit(d)
                }
            }
        }
    }

    // ------------------------------------------------------------------
    // 发送窗口 / 重传 / 保活
    // ------------------------------------------------------------------

    private fun pumpBacklog() {
        while (true) {
            val front = backlog.peekFirst() ?: return
            // 至少放一条进去，避免单条大消息超过窗口把自己卡死
            if (!unacked.isEmpty() && (unacked.size >= MAX_INFLIGHT_MSGS || inflightBytes + front.wireBytes > MAX_INFLIGHT_BYTES)) {
                return
            }
            val msg = backlog.pollFirst() ?: return
            val sentAt = nowMs()
            msg.firstSent = sentAt
            msg.lastSent = sentAt
            msg.rto = rtoFor()
            msg.timely = outQueue.isEmpty()
            inflightBytes += msg.wireBytes
            sentFrags += msg.frags.size
            for (d in msg.frags) {
                if (outQueue.size >= OUT_QUEUE_MAX) {
                    outQueue.pollFirst()
                    queueDropped += 1
                }
                outQueue.addLast(d)
            }
            unacked[msg.seq] = msg
        }
    }

    /** 摘掉“每片都已被确认”的消息（对端已收全，只等有序交付）。 */
    private fun pruneFullyAcked() {
        val done = ArrayList<Int>()
        for ((seq, m) in unacked) {
            var all = true
            for (a in m.acked) {
                if (!a) {
                    all = false
                    break
                }
            }
            if (all) done.add(seq)
        }
        for (seq in done) {
            val msg = unacked.remove(seq) ?: continue
            inflightBytes -= msg.wireBytes
        }
    }

    /** 驱动重传与保活（不发数据也不会掉线）。 */
    private fun drive() {
        val now = nowMs()
        // ACK 腾出窗口后，把 backlog 里的消息放进来
        pumpBacklog()

        // 保活：每 1s 发一次 PING —— 不管有没有在发数据
        if (now - lastPingAt >= PING_IDLE_MS) {
            lastPingAt = now
            pingNonce += 1
            pingSentAt = now
            sendControl(TYPE_PING, pingNonce)
        }

        // 超时重传：队列里还有没发出去的数据时先不动 —— 它们只是“还没发”，不是“丢了”
        if (!outQueue.isEmpty()) {
            if (now - lastRecvAny > deadAfterMs) dead = true
            flush()
            return
        }
        var budget = DRIVE_BATCH
        val due = ArrayList<Int>()
        for ((seq, msg) in unacked) {
            if (budget == 0) break
            if (now - msg.lastSent >= msg.rto) {
                due.add(seq)
                budget -= 1
            }
        }
        val resend = ArrayList<ByteArray>()
        for (seq in due) {
            val msg = unacked[seq] ?: continue
            // 每轮最多补 RTO_BURST 片，并且从上次停下的位置继续（轮转补洞）
            val total = msg.frags.size
            val start = if (total == 0) 0 else msg.resendCursor % total
            var added = 0
            for (off in 0 until total) {
                val i = (start + off) % total
                if (!msg.acked[i]) {
                    resend.add(msg.frags[i])
                    added += 1
                    if (added >= RTO_BURST) break
                }
            }
            if (added == 0) continue
            msg.resendCursor = if (total == 0) 0 else (start + added) % total
            msg.lastSent = now
            msg.rto = minOf(msg.rto * 2, MAX_RTO_MS.toLong())
            msg.retries += 1
        }
        if (resend.isNotEmpty()) {
            retransmits += resend.size
            rtoRetrans += resend.size
            for (d in resend) emit(d)
        }

        // 死链判定
        if (now - lastRecvAny > deadAfterMs) dead = true
        pruneFullyAcked()

        // 有未完成的重组消息时，即使一直没有新分片到达也要按限流节奏补发 ACK/NACK，
        // 否则“尾缺口”只能等对端 RTO 才被补上（规范 §6.3 的 NACK 限流在 sendAck 内部）
        if (recvMsgs.isNotEmpty()) sendAck(false)

        flush()
    }

    private fun flush() {
        val addr = sendAddress()
        val relayAddr = relay
        var sent = 0
        while (true) {
            val front = outQueue.peekFirst() ?: return
            if (sent >= FLUSH_BURST) return
            sent += 1
            try {
                // relay 模式：加 [0x10][dst_tag] 信封后发给 relay，由它按房间转发
                val datagram = if (relayAddr != null) RelayEnvelope.wrap(front) else front
                // Android 的 DatagramChannel 无 write(buf, addr) 重载，用 send()
                val n = channel.send(ByteBuffer.wrap(datagram), addr)
                if (n == 0) return
                sentBytes += front.size
                outQueue.pollFirst()
                lastSendAny = nowMs()
            } catch (_: java.nio.channels.ClosedChannelException) {
                return
            } catch (e: Exception) {
                // 非致命（例如 Windows 上 ICMP 端口不可达的回灌）：丢掉这一包，交给重传
                outQueue.pollFirst()
            }
        }
    }

    /** relay 模式下所有包发给 relay（由它转发），直连模式发给对端。 */
    private fun sendAddress(): java.net.SocketAddress = relay ?: peer

    /** 入队一个已组好的数据报并尽力刷出去。 */
    private fun emit(datagram: ByteArray) {
        if (outQueue.size >= OUT_QUEUE_MAX) {
            outQueue.pollFirst()
            queueDropped += 1
        }
        outQueue.addLast(datagram)
        flush()
    }

    /** 发一个控制/ACK 包。 */
    private fun emitInner(inner: ByteArray) {
        emit(inner)
    }

    private fun sendControl(kind: Int, nonce: Int) {
        emitInner(UdpWire.controlPacket(kind, connId, nonce))
    }

    private fun updateRtt(rtt: Long) {
        val ms = rtt.toFloat()
        if (srttMs <= 0f) {
            srttMs = ms
            return
        }
        val diff = kotlin.math.abs(srttMs - ms)
        rttvarMs = if (rttvarMs <= 0f) diff else rttvarMs * 0.75f + diff * 0.25f
        srttMs = srttMs * 0.875f + ms * 0.125f
    }

    private fun rtoFor(): Long {
        if (srttMs <= 0f) return MIN_RTO_MS.toLong()
        val jitter = kotlin.math.max(rttvarMs * 4f, 20f)
        val ms = srttMs * 2f + jitter
        val base = if (ms.isFinite() && ms > 0f) ms.toLong() else MIN_RTO_MS.toLong()
        return base.coerceIn(MIN_RTO_MS.toLong(), MAX_RTO_MS.toLong())
    }

    private fun tuneSocketBuffers() {
        try {
            channel.setOption(java.net.StandardSocketOptions.SO_RCVBUF, SOCKET_BUFFER)
        } catch (_: Exception) {
        }
        try {
            channel.setOption(java.net.StandardSocketOptions.SO_SNDBUF, SOCKET_BUFFER)
        } catch (_: Exception) {
        }
    }

    private fun deadMessage(): String = "udp: 对端 " + String.format("%.1f", deadAfterMs / 1000.0) + " 秒无响应（NAT 映射可能已过期）"

    override fun toString(): String =
        "UdpLink(" + path.wireName + " peer=" + peer + (if (relay != null) " relay=" + relay else "") + ")"

    /** 诊断快照（单测排障用）。 */
    internal fun debugCounters(): String = synchronized(lock) {
        val head = unacked.values.firstOrNull()
        "sent=$sentFrags recv=$recvFrags retr=$retransmits rto=$rtoRetrans nackRetr=$nackRetrans " +
            "acks=$acksSent nacks=$nacksSent qdrop=$queueDropped outq=" + outQueue.size +
            " backlog=" + backlog.size + " unacked=" + unacked.size + " recvPending=" + recvMsgs.size +
            " expect=" + expectSeq + " srtt=" + srttMs +
            " driverAlive=" + driver.isAlive + " driverState=" + driver.state + " dead=" + dead +
            " closed=" + closed + " selOpen=" + selector.isOpen +
            (if (head == null) "" else " headSeq=" + head.seq + " frags=" + head.frags.size + " cursor=" + head.resendCursor + " rto=" + head.rto)
    }

    /** 诊断：当前等待重组的消息状态。 */
    internal fun debugRecvPending(): String = synchronized(lock) {
        recvMsgs.entries.joinToString("; ") { (seq, m) ->
            "seq=" + seq + " got=" + m.got + "/" + m.total + " maxFrag=" + m.maxFrag + " missing=" + m.missing(nowMs()).size + " stale=" + (nowMs() - m.lastSeen)
        }
    }

    // ------------------------------------------------------------------
    // 内部结构
    // ------------------------------------------------------------------

    private class SendMsg(
        val seq: Int,
        val frags: List<ByteArray>,
        val acked: BooleanArray,
        var firstSent: Long,
        var lastSent: Long,
        var rto: Long,
        var retries: Int,
        var resendCursor: Int,
        var timely: Boolean,
        val wireBytes: Int,
    )

    private class RecvMsg(val total: Int, now: Long) {
        val frags: Array<ByteArray?> = arrayOfNulls(total)
        val notified: BooleanArray = BooleanArray(total)
        var got = 0
        var lastSeen = now
        var maxFrag = 0
        val firstSeen = now

        val complete: Boolean get() = got == total

        /**
         * 缺片下标（最多 MAX_NACK 个）。只报“已见到的最高分片”之前的缺口；
         * 尾缺口只有整条消息停滞 NACK_STALE 后才算真丢。
         */
        fun missing(now: Long): List<Int> {
            val out = ArrayList<Int>(MAX_NACK)
            var i = 0
            while (i < maxFrag && i < total) {
                if (frags[i] == null) out.add(i)
                if (out.size >= MAX_NACK) return out
                i += 1
            }
            if (out.size < MAX_NACK && now - lastSeen >= NACK_STALE_MS) {
                var j = maxFrag
                while (j < total && out.size < MAX_NACK) {
                    if (frags[j] == null) out.add(j)
                    j += 1
                }
            }
            return out
        }
    }

    companion object {
        private const val INBOX_MAX = 4096
        private val SENTINEL_CLOSED = Any()
        private val SENTINEL_DEAD = Any()

        private fun nowMs(): Long = System.nanoTime() / 1_000_000L
    }
}