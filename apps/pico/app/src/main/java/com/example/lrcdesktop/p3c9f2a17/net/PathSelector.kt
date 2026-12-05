package com.example.lrcdesktop.p3c9f2a17.net

/**
 * 建链策略：信令交换地址 → 双向 0xFF 打洞 → 成功走 [Path.DIRECT_UDP]；
 * 打洞失败（对称 NAT / 同 NAT 无 hairpin）**自动降级**到 [Path.RELAY_UDP] 由 relay 转发。
 *
 * 只有信令不可达、房间无人这类"根本没连上 relay"的错误才会抛 [LinkException]。
 */
class PathSelector(private val endpoint: Endpoint) {

    /**
     * 建立一条尚未握手的链路（直连或 relay 转发）。
     *
     * @param roomEmptyWaitMs 房间暂时无人时最多等多久（账号模式用：被控端要等心跳看到
     *   pending session 才会去 relay 登记，主控端先到是常态）。测试/调试传 0 保持快速失败。
     */
    fun connect(progress: (String) -> Unit = {}, roomEmptyWaitMs: Int = 0): Link {
        val signal = endpoint.signalAddress()
            ?: throw LinkException("信令地址无效：" + endpoint.signal)
        progress("P2P 打洞连接 " + signal + " …")
        val established = try {
            RelayClient.connectOrRelay(signal, endpoint.room, PUNCH_MS, roomEmptyWaitMs = roomEmptyWaitMs)
        } catch (e: RelayException) {
            throw LinkException("P2P 打洞失败：" + (e.message ?: e.kind.name), e)
        }
        // relay 模式下 sendAddress 指向 relay，接收时自动剥掉 0x90 信封
        val link = UdpLink(
            established.channel,
            established.peer,
            relay = if (established.viaRelay) signal else null,
        )
        if (established.viaRelay) {
            progress("打洞失败，已改走 relay 转发")
        } else {
            progress("已建立 " + link.path.wireName)
        }
        return link
    }

    companion object {
        /** 双向 0xFF 探测预算；与被控端 lrc-host 的 PUNCH_TIMEOUT（2 秒）一致。 */
        const val PUNCH_MS = 2000
    }
}
