package com.example.lrcdesktop.p3c9f2a17.speech

import java.io.ByteArrayInputStream
import java.io.ByteArrayOutputStream
import java.io.IOException
import java.net.URL
import java.security.cert.Certificate
import javax.net.ssl.HttpsURLConnection
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertThrows
import org.junit.Test

class PcSpeechTest {
    private val endpoint = "https://example.test:8643/asr"
    private val token = "test-token"

    @Test fun validatesHttpsAndCredentialsBeforeRecording() {
        assertEquals(endpoint, PcSpeech.validatedUrl(endpoint, token)?.toString())
        for (unsafe in listOf("http://example.test", "/asr", "https://user@pc.test", "$endpoint#frag")) {
            assertNull(PcSpeech.validatedUrl(unsafe, token))
        }
        assertNull(PcSpeech.validatedUrl(endpoint, ""))
        assertNull(PcSpeech.validatedUrl(endpoint, "token\r\nInjected: value"))
    }

    @Test fun wavIsLittleEndianPcmAndOnlyIncludesRecordedSamples() {
        val wav = PcSpeech.wav(shortArrayOf(0x1234, -2, 1), 2)
        val expected = "524946462800000057415645666d74201000000001000100803e0000007d0000" +
            "0200100064617461040000003412feff"
        assertEquals(expected, wav.joinToString("") { "%02x".format(it) })
    }

    @Test fun recordingLimitIsSixtySeconds() {
        val samples = ShortArray(60 * 16_000 + 1)
        assertEquals(1_920_044, PcSpeech.wav(samples, samples.lastIndex).size)
        assertThrows(IllegalArgumentException::class.java) { PcSpeech.wav(samples, samples.size) }
        assertThrows(IllegalArgumentException::class.java) { PcSpeech.wav(samples, 0) }
    }

    private inner class Request(val status: Int, val response: String) : HttpsURLConnection(URL(endpoint)) {
        val body = ByteArrayOutputStream()
        override fun getOutputStream() = body
        override fun getResponseCode() = status
        override fun getInputStream() = ByteArrayInputStream(response.toByteArray())
        override fun connect() {}
        override fun disconnect() {}
        override fun usingProxy() = false
        override fun getCipherSuite() = ""
        override fun getLocalCertificates(): Array<Certificate>? = null
        override fun getServerCertificates(): Array<Certificate> = emptyArray()
    }

    @Test fun requestCarriesExactWavAndNoRedirect() {
        val response = """{"text":"你好"}"""
        val request = Request(200, response)
        val audio = PcSpeech.wav(shortArrayOf(1234), 1)
        assertEquals(response, PcSpeech.postAudio(request, token, audio))
        assertFalse(request.instanceFollowRedirects)
        assertFalse(request.useCaches)
        assertEquals("POST", request.requestMethod)
        assertEquals("Bearer $token", request.getRequestProperty("Authorization"))
        assertEquals("audio/wav", request.getRequestProperty("Content-Type"))
        assertArrayEquals(audio, request.body.toByteArray())
    }

    @Test fun rejectsRedirectsAuthFailuresAndHugeResponses() {
        for (status in listOf(301, 307, 401, 500)) {
            val request = Request(status, "")
            assertThrows(IOException::class.java) { PcSpeech.postAudio(request, token, byteArrayOf(1)) }
            assertFalse(request.instanceFollowRedirects)
        }
        val oversized = Request(200, "a".repeat(65_537))
        assertThrows(IOException::class.java) { PcSpeech.postAudio(oversized, token, byteArrayOf(1)) }
    }

    @Test fun cancellingDuringConnectionPreventsSendingAudio() {
        val request = Request(200, "")
        var checks = 0
        assertThrows(IOException::class.java) {
            PcSpeech.postAudio(request, token, byteArrayOf(1)) { ++checks == 2 }
        }
        assertEquals(0, request.body.size())
    }
}
