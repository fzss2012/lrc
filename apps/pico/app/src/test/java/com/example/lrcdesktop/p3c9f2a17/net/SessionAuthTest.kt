package com.example.lrcdesktop.p3c9f2a17.net

import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class SessionAuthTest {

    private fun serverHello() = ServerHello(
        version = 1,
        width = 1920,
        height = 1080,
        rotation = 0,
        nonceS = ByteArray(16) { (it + 1).toByte() },
    )

    @Test
    fun sessionHelloCarriesRouteByte() {
        val id = ByteArray(16) { 0x0A }
        val nonce = ByteArray(16) { 0x0B }
        val payload = Proto.sessionHello(id, nonce, SessionRoute.DIRECT_UDP)
        assertEquals(MsgType.SESSION_HELLO, payload[0].toInt())
        assertEquals(1, payload[1].toInt())   // version 小端低字节
        assertEquals(0, payload[2].toInt())
        assertEquals(16 + 2 + 1, 19)          // 头部长度固定
        assertEquals(0x0A, payload[3].toInt())
        assertEquals(0x0B, payload[19].toInt())
        assertEquals(0, payload[35].toInt())  // route
        assertEquals(36, payload.size)
    }

    @Test
    fun serverHelloEncodingMatchesWireFormat() {
        val hello = serverHello()
        val bytes = Proto.serverHello(hello)
        assertEquals(MsgType.SERVER_HELLO, bytes[0].toInt())
        // version(2) + width(4) + height(4) + rotation(2) + nonce(16)
        assertEquals(1 + 2 + 4 + 4 + 2 + 16, bytes.size)
        assertEquals(0x80.toByte(), bytes[3])   // 1920 小端 = 0x00000780
        assertEquals(0x07.toByte(), bytes[4])
    }

    @Test
    fun controllerAndHostProofsDifferByRole() {
        val secret = "a".repeat(64)
        val hello = Proto.sessionHello(ByteArray(16) { 1 }, ByteArray(16) { 2 }, SessionRoute.DIRECT_UDP)
        val server = Proto.serverHello(serverHello())
        val host = SessionAuth.hostProof(secret, hello, server)
        val controller = SessionAuth.controllerProof(secret, hello, server)
        assertEquals(32, host.size)
        assertFalse(host.contentEquals(controller))
        assertTrue(SessionAuth.verifyHost(secret, hello, server, host))
    }

    @Test
    fun proofIsBoundToRouteAndNonces() {
        val secret = "b".repeat(64)
        val hello = Proto.sessionHello(ByteArray(16) { 1 }, ByteArray(16) { 2 }, SessionRoute.DIRECT_UDP)
        val server = Proto.serverHello(serverHello())
        val tag = SessionAuth.hostProof(secret, hello, server)

        val otherRoute = Proto.sessionHello(ByteArray(16) { 1 }, ByteArray(16) { 2 }, SessionRoute.TCP)
        assertFalse(SessionAuth.verifyHost(secret, otherRoute, server, tag))

        val otherNonce = Proto.sessionHello(ByteArray(16) { 1 }, ByteArray(16) { 9 }, SessionRoute.DIRECT_UDP)
        assertFalse(SessionAuth.verifyHost(secret, otherNonce, server, tag))

        assertFalse(SessionAuth.verifyHost("c".repeat(64), hello, server, tag))
    }

    @Test
    fun parseIdAndSecretValidation() {
        val id = SessionAuth.parseId("0123456789abcdef0123456789abcdef")
        assertNotNull(id)
        assertEquals(16, id!!.size)
        assertEquals(0x01, id[0].toInt())
        assertEquals(0xef.toByte(), id[15])
        assertNull(SessionAuth.parseId("0123"))
        assertNull(SessionAuth.parseId("zz23456789abcdef0123456789abcdef"))

        assertTrue(SessionAuth.validSecret("a".repeat(64)))
        assertFalse(SessionAuth.validSecret("a".repeat(63)))
        assertFalse(SessionAuth.validSecret("g".repeat(64)))
    }

    @Test
    fun routeLabelsRoundTrip() {
        for ((label, code) in listOf(
            "direct_udp" to SessionRoute.DIRECT_UDP,
            "relay_udp" to SessionRoute.RELAY_UDP,
            "tcp" to SessionRoute.TCP,
            "ssh_tunnel" to SessionRoute.TUNNEL,
        )) {
            assertEquals(code, SessionRoute.of(label))
            assertEquals(label, SessionRoute.label(code))
        }
    }
}
