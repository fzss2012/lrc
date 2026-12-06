package com.example.lrcdesktop.p3c9f2a17.net

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotEquals
import org.junit.Test

class DeviceCatalogTest {

    private fun device(
        id: String,
        name: String,
        status: DeviceStatus = DeviceStatus.AVAILABLE,
        lastSeen: Long = 0,
    ) = Device(id = id, name = name, status = status, lastSeen = lastSeen, room = 1L)

    @Test
    fun duplicateNamesAreSelectableEvenWhenShortIdsCollide() {
        val devices = listOf(device("11000000", "工作电脑"), device("22000000", "工作电脑"))
        assertNotEquals(
            DeviceCatalog.row(devices[0], devices),
            DeviceCatalog.row(devices[1], devices),
        )
        assertEquals("独立名称", DeviceCatalog.displayName(devices[0].id, "独立名称", devices))
    }

    @Test
    fun uniqueNameHasNoSuffix() {
        val device = device("0123456789abcdef", "客厅主机")
        assertEquals("客厅主机", DeviceCatalog.displayName(device.id, device.name, listOf(device)))
    }

    @Test
    fun suffixUsesTailOfId() {
        val a = device("aaaaaa1111111111", "台式机")
        val b = device("aaaaaa2222222222", "台式机")
        val named = DeviceCatalog.displayName(a.id, a.name, listOf(a, b))
        assertEquals(true, named.endsWith("111111"))
        assertEquals("台式机 · " + a.id.takeLast(6), named)
    }

    @Test
    fun statusTextMatchesWindowsPanel() {
        assertEquals("可连接", DeviceCatalog.statusText(device("1", "x", DeviceStatus.AVAILABLE)))
        assertEquals("正在准备", DeviceCatalog.statusText(device("1", "x", DeviceStatus.PREPARING)))
        assertEquals("被控已关闭", DeviceCatalog.statusText(device("1", "x", DeviceStatus.DISABLED)))
        assertEquals("使用中", DeviceCatalog.statusText(device("1", "x", DeviceStatus.BUSY)))
        assertEquals(
            "离线 · 最后在线 未知",
            DeviceCatalog.statusText(device("1", "x", DeviceStatus.OFFLINE, 0)),
        )
    }

    @Test
    fun pathNameMapsAllKnownWireNames() {
        assertEquals("UDP 直连", DeviceCatalog.pathName("direct_udp"))
        assertEquals("UDP 中继", DeviceCatalog.pathName("relay_udp"))
        assertEquals("TCP 直连", DeviceCatalog.pathName("tcp"))
        assertEquals("TCP 直连", DeviceCatalog.pathName("direct_tcp"))
        assertEquals("SSH 隧道", DeviceCatalog.pathName("ssh_tunnel"))
        assertEquals("unknown_path", DeviceCatalog.pathName("unknown_path"))
    }

    @Test
    fun localTimeFormatsUnixSeconds() {
        assertEquals("未知", DeviceCatalog.localTime(0))
        assertEquals("未知", DeviceCatalog.localTime(-5))
        // 2026-12-04T13:00:00Z
        val text = DeviceCatalog.localTime(1796389200)
        assertEquals(16, text.length)
        assertEquals(true, text.startsWith("2026-12-04"))
    }
}
