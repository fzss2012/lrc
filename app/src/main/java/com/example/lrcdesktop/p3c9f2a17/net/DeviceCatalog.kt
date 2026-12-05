package com.example.lrcdesktop.p3c9f2a17.net

import java.time.Instant
import java.time.ZoneId
import java.time.format.DateTimeFormatter

/**
 * 设备列表的展示规则，逐函数对齐 D:\lrc\crates\lrc-panel\src\devices.rs。
 *
 * 这些文案是 Windows 面板的产品口径，Android 端必须一致，否则两端看到的状态对不上。
 */
object DeviceCatalog {

    private val TIME = DateTimeFormatter.ofPattern("yyyy-MM-dd HH:mm")

    /**
     * 同名设备加稳定短后缀。
     *
     * 后缀取设备 ID 的**尾部**，长度取"与其他同名设备的最长公共后缀 + 1"，且不少于 6 位。
     * 这样 ID 尾部不同的两台同名设备一定显示得开。
     */
    fun displayName(id: String, name: String, devices: List<Device>): String {
        val others = devices.filter { it.name == name && it.id != id }
        if (others.isEmpty()) return name
        val reversed = id.reversed()
        val common = others.maxOfOrNull { other ->
            val o = other.id.reversed()
            var n = 0
            while (n < minOf(o.length, reversed.length) && o[n] == reversed[n]) n++
            n
        } ?: 0
        val take = maxOf(common + 1, 6)
        val suffix = reversed.take(take).reversed()
        return name + " · " + suffix
    }

    /** 首页一行：名称 + 状态。 */
    fun row(device: Device, devices: List<Device>): String =
        displayName(device.id, device.name, devices) + "    " + statusText(device)

    fun statusText(device: Device): String = when (device.status) {
        DeviceStatus.AVAILABLE -> "可连接"
        DeviceStatus.PREPARING -> "正在准备"
        DeviceStatus.DISABLED -> "被控已关闭"
        DeviceStatus.BUSY -> "使用中"
        DeviceStatus.OFFLINE -> "离线 · 最后在线 " + localTime(device.lastSeen)
    }

    /** 目录给的是 Unix 秒；0 表示从未在线。 */
    fun localTime(unixSeconds: Long): String {
        if (unixSeconds <= 0L) return "未知"
        return try {
            Instant.ofEpochSecond(unixSeconds).atZone(ZoneId.systemDefault()).format(TIME)
        } catch (e: Exception) {
            "未知"
        }
    }

    /** 传输路径的中文名，和 Windows 面板一致。 */
    fun pathName(path: String): String = when (path) {
        "direct_udp" -> "UDP 直连"
        "relay_udp" -> "UDP 中继"
        "tcp", "direct_tcp" -> "TCP 直连"
        "tunnel", "tunnel_tcp", "ssh", "ssh_tunnel" -> "SSH 隧道"
        else -> path
    }
}
