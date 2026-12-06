package com.example.lrcdesktop.p3c9f2a17.net

import java.io.ByteArrayOutputStream

class ProtocolException(message: String) : Exception(message)

/** 小端顺序读，与 D:\lrc\crates\lrc-proto 的 Reader 一致。 */
class ByteReader(private val buf: ByteArray) {
    var pos = 0
        private set

    fun remaining(): Int = buf.size - pos

    fun u8(): Int {
        if (pos >= buf.size) throw ProtocolException("truncated")
        return buf[pos++].toInt() and 0xff
    }

    fun u16(): Int = u8() or (u8() shl 8)
    fun u32(): Int = u16() or (u16() shl 16)
    fun i32(): Int = u32()
    fun i16(): Int = u16().toShort().toInt()
    fun u64(): Long = (u32().toLong() and 0xffffffffL) or ((u32().toLong() and 0xffffffffL) shl 32)
    fun bool(): Boolean = u8() != 0

    fun bytes(n: Int): ByteArray {
        if (n < 0 || pos + n > buf.size) throw ProtocolException("truncated")
        val out = buf.copyOfRange(pos, pos + n)
        pos += n
        return out
    }
}

class ByteWriter {
    private val out = ByteArrayOutputStream(256)

    fun u8(v: Int) = out.write(v and 0xff)
    fun u16(v: Int) { u8(v); u8(v ushr 8) }
    fun u32(v: Int) { u16(v); u16(v ushr 16) }
    fun i32(v: Int) = u32(v)
    fun i16(v: Int) = u16(v)
    fun u64(v: Long) { u32(v.toInt()); u32((v ushr 32).toInt()) }
    fun bool(b: Boolean) = u8(if (b) 1 else 0)
    fun bytes(b: ByteArray) { out.write(b, 0, b.size) }

    fun toByteArray(): ByteArray = out.toByteArray()
}
