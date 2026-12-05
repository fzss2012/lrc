package com.example.lrcdesktop.p3c9f2a17.net

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Assert.fail
import org.junit.Test

class DirectoryClientTest {

    @Test
    fun escapeMatchesRustUnreservedSet() {
        assertEquals("abc-_.~AZ09", DirectoryClient.escape("abc-_.~AZ09"))
        assertEquals("a%20b", DirectoryClient.escape("a b"))
        assertEquals("%E5%AE%A2%E5%8E%85", DirectoryClient.escape("客厅"))
        assertEquals("%09", DirectoryClient.escape("\t"))
        assertEquals("%25", DirectoryClient.escape("%"))
        assertEquals("%2B", DirectoryClient.escape("+"))
    }

    @Test
    fun unescapeRejectsBrokenPercent() {
        assertEquals("客厅\t%+&", DirectoryClient.unescape("%E5%AE%A2%E5%8E%85%09%25%2B%26"))
        for (bad in listOf("%", "%4", "%FG", "%zz")) {
            try {
                DirectoryClient.unescape(bad)
                fail("应当拒绝非法编码: " + bad)
            } catch (expected: DirectoryException) {
                assertEquals(DirectoryException.Kind.UNAVAILABLE, expected.kind)
            }
        }
    }

    @Test
    fun snapshotRoundTripsUnicodeAndSeparators() {
        val text = listOf(
            "snapshot\t" + 12,
            DirectoryClient.escape("device") + "\t" + DirectoryClient.escape("a") + "\t" +
                DirectoryClient.escape("客厅\t%+&") + "\t" + DirectoryClient.escape("busy") + "\t" +
                DirectoryClient.escape("10") + "\t" + DirectoryClient.escape("41"),
            DirectoryClient.escape("session") + "\t" + DirectoryClient.escape("s") + "\t" +
                DirectoryClient.escape("b") + "\t" + DirectoryClient.escape("a") + "\t" +
                DirectoryClient.escape("pending") + "\t" + DirectoryClient.escape(""),
        ).joinToString("\n")

        val snapshot = DirectoryClient.decodeSnapshot(text)
        assertEquals(12L, snapshot.updatedAt)
        assertEquals(1, snapshot.devices.size)
        val device = snapshot.devices[0]
        assertEquals("a", device.id)
        assertEquals("客厅\t%+&", device.name)
        assertEquals(DeviceStatus.BUSY, device.status)
        assertEquals(10L, device.lastSeen)
        assertEquals(41L, device.room)
        assertEquals(1, snapshot.sessions.size)
        assertEquals("pending", snapshot.sessions[0].phase)
        assertEquals("", snapshot.sessions[0].path)
    }

    @Test
    fun snapshotRejectsUnknownStatusAndRowTag() {
        val badStatus = "snapshot\t1\ndevice\tid\t%FG\toffline\t0\t1"
        try {
            DirectoryClient.decodeSnapshot(badStatus)
            fail("非法百分号编码应当被拒绝")
        } catch (expected: DirectoryException) {
            assertEquals(DirectoryException.Kind.UNAVAILABLE, expected.kind)
        }

        val badTag = "snapshot\t1\nbogus\t1\t2\t3\t4\t5"
        try {
            DirectoryClient.decodeSnapshot(badTag)
            fail("未知行类型应当被拒绝")
        } catch (expected: DirectoryException) {
            assertEquals(DirectoryException.Kind.UNAVAILABLE, expected.kind)
        }

        val badHead = "not-a-snapshot\t1"
        try {
            DirectoryClient.decodeSnapshot(badHead)
            fail("首行非法应当被拒绝")
        } catch (expected: DirectoryException) {
            assertEquals(DirectoryException.Kind.UNAVAILABLE, expected.kind)
        }
    }

    @Test
    fun grantMapsEmptyTcpAndTunnelToNull() {
        val fields = listOf("gid", "secret", "ctrl", "tgt", "工作电脑", "1.2.3.4:7801", "42", "", "", "90")
        val grant = DirectoryClient.decodeGrant(fields.joinToString("\t") { DirectoryClient.escape(it) } + "\n")
        assertEquals("gid", grant.id)
        assertEquals("secret", grant.secret)
        assertEquals("工作电脑", grant.targetName)
        assertEquals("1.2.3.4:7801", grant.signal)
        assertEquals(42L, grant.room)
        assertNull(grant.tcp)
        assertNull(grant.tunnel)
        assertEquals(90L, grant.ttlSecs)
    }

    @Test
    fun roomAboveIntMaxDecodes() {
        // 真实踩到：头显分到的房间号 3625485763 > Int.MAX_VALUE
        val fields = listOf("gid", "secret", "ctrl", "tgt", "PICO", "1.2.3.4:7801", "3625485763", "", "", "90")
        val grant = DirectoryClient.decodeGrant(fields.joinToString("	") { DirectoryClient.escape(it) })
        assertEquals(3625485763L, grant.room)
        assertEquals(3625485763L.toInt(), grant.room.toInt())

        val text = listOf(
            "snapshot	1",
            listOf("device", "a", "PICO", "disabled", "1", "3625485763")
                .joinToString("	") { DirectoryClient.escape(it) },
        ).joinToString("\n")
        assertEquals(3625485763L, DirectoryClient.decodeSnapshot(text).devices[0].room)
    }

    @Test
    fun deviceIdMustBeSixteenHex() {
        assertTrue(DirectoryClient.validDeviceId("0123456789abcdef"))
        assertTrue(DirectoryClient.validDeviceId("ABCDEF0123456789"))
        assertTrue(!DirectoryClient.validDeviceId("lrc-probe-0001"))
        assertTrue(!DirectoryClient.validDeviceId("0123456789abcde"))
    }
}
