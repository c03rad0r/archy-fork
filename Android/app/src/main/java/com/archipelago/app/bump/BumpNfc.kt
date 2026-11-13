package com.archipelago.app.bump

import android.app.Activity
import android.content.ComponentName
import android.nfc.NfcAdapter
import android.nfc.cardemulation.CardEmulation
import android.nfc.cardemulation.HostApduService
import android.nfc.tech.IsoDep
import android.util.Log
import android.os.Build
import android.os.Bundle
import android.os.SystemClock
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.withContext
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicLong
import kotlin.random.Random

/** No persistent invitations: HCE is inert outside an explicitly open Bump screen. */
internal object BumpNfcSession {
    @Volatile var exchange: BumpExchange? = null
    @Volatile var expiresAt = 0L
    @Volatile var busyUntil = 0L
    fun clear() { exchange = null; expiresAt = 0; busyUntil = 0 }
}

class BumpCardService : HostApduService() {
    override fun processCommandApdu(commandApdu: ByteArray?, extras: Bundle?): ByteArray {
        if (SystemClock.elapsedRealtime() >= BumpNfcSession.expiresAt) return BumpExchange.BAD
        val exchange = BumpNfcSession.exchange ?: return BumpExchange.BAD
        BumpNfcSession.busyUntil = SystemClock.elapsedRealtime() + 3000
        return exchange.process(commandApdu ?: return BumpExchange.BAD)
    }
    override fun onDeactivated(reason: Int) { BumpNfcSession.busyUntil = 0 }
}

/** Alternating reader/card roles let either phone initiate without a sender chooser.
 * Random dwell avoids two identical phones remaining in lockstep. ISO-DEP work
 * runs on Android's reader callback thread, never the UI thread.
 */
class BumpNfc(private val activity: Activity) {
    private val adapter = NfcAdapter.getDefaultAdapter(activity)
    private val generation = AtomicLong()
    @Volatile private var active = false
    @Volatile private var connection: IsoDep? = null
    fun available(): Boolean = adapter != null && activity.packageManager.hasSystemFeature("android.hardware.nfc.hce")
    fun enabled(): Boolean = adapter?.isEnabled == true

    /** Keep Android's generic NDEF polling out of the preparation/verification
     * windows. Otherwise nearby HCE wallets can open their app chooser. */
    fun hold() {
        val nfc=adapter ?: return
        if(!nfc.isEnabled)return
        nfc.disableReaderMode(activity)
        if(Build.VERSION.SDK_INT>=35) {
            nfc.setDiscoveryTechnology(activity,NfcAdapter.FLAG_READER_DISABLE,NfcAdapter.FLAG_LISTEN_DISABLE)
        } else {
            nfc.enableReaderMode(activity,{},readerFlags,null)
        }
    }

    private fun cardWindow(nfc:NfcAdapter) {
        nfc.disableReaderMode(activity)
        if(Build.VERSION.SDK_INT>=35) {
            // Listen ONLY. disableReaderMode alone restores normal polling,
            // which selects the generic NDEF AID on the other phone.
            nfc.setDiscoveryTechnology(activity,NfcAdapter.FLAG_READER_DISABLE,NfcAdapter.FLAG_LISTEN_NFC_PASSIVE_A)
        }
    }
    private val readerFlags=NfcAdapter.FLAG_READER_NFC_A or NfcAdapter.FLAG_READER_SKIP_NDEF_CHECK or NfcAdapter.FLAG_READER_NO_PLATFORM_SOUNDS

    suspend fun exchange(local: BumpInvite): BumpInvite = withContext(Dispatchers.Main.immediate) {
        check(available() && enabled()) { "Turn on NFC to bump phones" }
        val nfc = requireNotNull(adapter)
        val card = CardEmulation.getInstance(nfc)
        val result = CompletableDeferred<BumpInvite>()
        val session = generation.incrementAndGet()
        val reading = AtomicBoolean(false)
        val completed = AtomicBoolean(false)
        active = true
        Log.d("BumpNfc", "Exchange armed")
        fun receive(peer: BumpInvite) {
            if (active && generation.get() == session && completed.compareAndSet(false, true)) {
                Log.d("BumpNfc", "Invitation exchange complete")
                result.complete(peer)
            }
        }
        fun reject(failure: Exception) {
            if (active && generation.get() == session && completed.compareAndSet(false, true)) {
                Log.d("BumpNfc", "Exchange rejected: ${failure.javaClass.simpleName}")
                result.completeExceptionally(failure)
            }
        }
        BumpNfcSession.exchange = BumpExchange(local, ::reject, ::receive)
        BumpNfcSession.expiresAt = SystemClock.elapsedRealtime() + 120_000
        try {
            cardWindow(nfc)
            check(card.setPreferredService(activity, ComponentName(activity, BumpCardService::class.java))) {
                "NFC could not activate Bump. Close and reopen it."
            }
            while (active && generation.get() == session && !completed.get() && SystemClock.elapsedRealtime() < BumpNfcSession.expiresAt) {
                // Card window, extended while an APDU transaction is in flight.
                delay(Random.nextLong(650, 1500))
                if (!active || generation.get() != session || completed.get()) break
                if (SystemClock.elapsedRealtime() < BumpNfcSession.busyUntil) continue
                // Discovery overrides and reader mode must never overlap.
                if(Build.VERSION.SDK_INT>=35)nfc.resetDiscoveryTechnology(activity)
                nfc.enableReaderMode(activity, { tag ->
                    if (!active || generation.get() != session || !reading.compareAndSet(false, true)) return@enableReaderMode
                    val iso = IsoDep.get(tag)
                    try {
                        if (iso != null) {
                            if (!active || generation.get() != session) return@enableReaderMode
                            connection = iso
                            iso.connect()
                            Log.d("BumpNfc", "ISO-DEP connected")
                            iso.timeout = 1500
                            val size = BumpExchange.payload(iso.transceive(BumpExchange.SELECT))
                            require(size.size == 2)
                            val length = ((size[0].toInt() and 255) shl 8) or (size[1].toInt() and 255)
                            require(length in 1..BumpInvite.MAX_BYTES)
                            var bytes = byteArrayOf()
                            while (bytes.size < length) {
                                val chunk = BumpExchange.payload(iso.transceive(BumpExchange.command(0x10, bytes.size)))
                                require(chunk.isNotEmpty() && chunk.size <= BumpExchange.CHUNK && bytes.size + chunk.size <= length)
                                bytes += chunk
                            }
                            val peer = BumpInvite.parse(bytes)
                            val own = local.encode()
                            var offset = 0
                            while (offset < own.size) {
                                val chunk = own.copyOfRange(offset, minOf(offset + BumpExchange.CHUNK, own.size))
                                BumpExchange.payload(iso.transceive(BumpExchange.command(0x20, offset, chunk)))
                                offset += chunk.size
                            }
                            BumpExchange.payload(iso.transceive(BumpExchange.command(0x30, own.size)))
                            if (peer.did == local.did || peer.pubkey == local.pubkey) throw BumpSameNodeException()
                            require(peer.nonce != local.nonce)
                            receive(peer)
                        }
                    } catch (failure: BumpSameNodeException) {
                        reject(failure)
                    } catch (failure: Exception) {
                        Log.d("BumpNfc", "Exchange interrupted: ${failure.javaClass.simpleName}")
                        // Tag separation is normal. Keep waiting until the screen's deadline.
                    } finally {
                        runCatching { iso?.close() }
                        if (connection === iso) connection = null
                        reading.set(false)
                    }
                }, readerFlags, null)
                delay(Random.nextLong(650, 1500))
                while (reading.get()) delay(100)
                cardWindow(nfc)
            }
            check(completed.get()) { "No phone found. Open Bump on both phones and try again." }
            result.await()
        } finally {
            if(generation.get()==session) {
                active=false
                BumpNfcSession.clear()
                // Preserve quiet NFC until the overlay closes, including while
                // the backend verifies the invitations just exchanged.
                runCatching { hold() }
            }
        }
    }

    fun stop() {
        generation.incrementAndGet()
        active = false
        Log.d("BumpNfc", "Exchange stopped")
        BumpNfcSession.clear()
        runCatching { connection?.close() }
        runCatching { adapter?.disableReaderMode(activity) }
        if(Build.VERSION.SDK_INT>=35)runCatching { adapter?.resetDiscoveryTechnology(activity) }
        runCatching { adapter?.let { CardEmulation.getInstance(it).unsetPreferredService(activity) } }
    }
}
