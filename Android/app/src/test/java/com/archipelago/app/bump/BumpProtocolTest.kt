package com.archipelago.app.bump

import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import java.util.Base64

@RunWith(RobolectricTestRunner::class)
class BumpProtocolTest {
    private fun invite(id: Char, trust: String? = "observer"): BumpInvite {
        val json = JSONObject().put("did", BumpInvite.didForKey(id.toString().repeat(64))).put("pubkey", id.toString().repeat(64))
            .put("onion", "example.onion").put("token", id.toString().repeat(32))
        if (trust != null) json.put("trust", trust)
        val code = "fed1:" + Base64.getUrlEncoder().withoutPadding().encodeToString(json.toString().toByteArray())
        return BumpInvite.create(code,"Node $id")
    }
    @Test fun observerPayloadRoundTripsWithoutCredentials() {
        val original=invite('a')
        assertEquals(original,BumpInvite.parse(original.encode()))
        assertFalse(String(original.encode()).contains("password"))
    }
    @Test fun refusesTrustedAndLegacyInvites() {
        assertThrows(IllegalArgumentException::class.java) { invite('a',"trusted") }
        assertThrows(IllegalArgumentException::class.java) { invite('a',null) }
    }
    @Test fun twoPhonesExchangeExactlyOnceOnlyAfterCompleteTransfer() {
        val a=invite('a'); val b=invite('b'); val received=mutableListOf<BumpInvite>()
        val host=BumpExchange(b) { received.add(it) }
        val size=BumpExchange.payload(host.process(BumpExchange.SELECT))
        val length=((size[0].toInt() and 255) shl 8) or (size[1].toInt() and 255)
        var remote=byteArrayOf()
        while(remote.size<length) remote+=BumpExchange.payload(host.process(BumpExchange.command(0x10,remote.size)))
        assertEquals(b,BumpInvite.parse(remote))
        val own=a.encode()
        var offset=0
        while(offset<own.size) {
            val chunk=own.copyOfRange(offset,minOf(offset+BumpExchange.CHUNK,own.size))
            BumpExchange.payload(host.process(BumpExchange.command(0x20,offset,chunk)))
            offset+=chunk.size
            assertTrue(received.isEmpty())
        }
        val commit=BumpExchange.command(0x30,own.size)
        assertArrayEquals(BumpExchange.OK,host.process(commit))
        assertEquals(listOf(a),received)
        assertArrayEquals(BumpExchange.BAD,host.process(commit))
        assertArrayEquals(BumpExchange.BAD,host.process(BumpExchange.SELECT))
    }
    @Test fun rejectsOutOfOrderTruncatedAndSelfPairing() {
        val a=invite('a'); var paired=false
        val host=BumpExchange(a) { paired=true }
        assertArrayEquals(BumpExchange.BAD,host.process(BumpExchange.command(0x20,0,byteArrayOf(1))))
        host.process(BumpExchange.SELECT)
        assertArrayEquals(BumpExchange.BAD,host.process(BumpExchange.command(0x20,10,byteArrayOf(1))))
        assertArrayEquals(BumpExchange.BAD,host.process(BumpExchange.command(0x30,0)))
        var offset=0; val bytes=a.encode()
        while(offset<bytes.size) {
            val chunk=bytes.copyOfRange(offset,minOf(offset+BumpExchange.CHUNK,bytes.size))
            host.process(BumpExchange.command(0x20,offset,chunk)); offset+=chunk.size
        }
        assertArrayEquals(BumpExchange.SAME_NODE,host.process(BumpExchange.command(0x30,offset)))
        assertFalse(paired)
    }
    @Test fun sameNodeOnDifferentPhonesReportsFailureToBothWithoutPeering() {
        val local=invite('a'); val remote=invite('a')
        assertNotEquals(local.nonce,remote.nonce)
        var failure: Exception?=null
        var paired=false
        val host=BumpExchange(local,{ failure=it }) { paired=true }
        host.process(BumpExchange.SELECT)
        val bytes=remote.encode()
        var offset=0
        while(offset<bytes.size) {
            val chunk=bytes.copyOfRange(offset,minOf(offset+BumpExchange.CHUNK,bytes.size))
            BumpExchange.payload(host.process(BumpExchange.command(0x20,offset,chunk)))
            offset+=chunk.size
        }
        val response=host.process(BumpExchange.command(0x30,offset))
        assertTrue(failure is BumpSameNodeException)
        assertThrows(BumpSameNodeException::class.java) { BumpExchange.payload(response) }
        assertFalse(paired)
        assertArrayEquals(BumpExchange.BAD,host.process(BumpExchange.SELECT))
    }
    @Test fun rejectsOversizedPayloadBeforeJsonParsing() {
        assertThrows(IllegalArgumentException::class.java) { BumpInvite.parse(ByteArray(BumpInvite.MAX_BYTES+1)) }
    }
}
