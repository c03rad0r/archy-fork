package com.archipelago.app.fips

import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.hardware.usb.UsbAccessory
import android.hardware.usb.UsbDevice
import android.hardware.usb.UsbManager
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.os.ParcelFileDescriptor
import android.util.Log
import java.util.UUID

/** Android owns USB permission/enumeration; FIPS owns transferred descriptors.
 * Only runs when the explicitly selected USB native build exposes a generation.
 * The existing VPN service owns this controller: no extra service or global fd queue.
 */
internal class UsbMeshController(context: Context) : AutoCloseable {
    private val app = context.applicationContext
    private val usb = app.getSystemService(Context.USB_SERVICE) as UsbManager
    private val handler = Handler(Looper.getMainLooper())
    private val policy = UsbAttachmentPolicy()
    private val action = "${app.packageName}.USB_PERMISSION.${UUID.randomUUID()}"
    private data class Permission(val generation: Long, val intent: PendingIntent)
    private val pending = mutableMapOf<String, Permission>()
    private var requestId = 0
    private var registered = false
    @Volatile private var closed = false

    private val receiver = object : BroadcastReceiver() {
        override fun onReceive(context: Context, intent: Intent) {
            if (closed) return
            when (intent.action) {
                action -> permissionResult(intent)
                UsbManager.ACTION_USB_DEVICE_DETACHED -> device(intent)?.let { detach(key(it)) }
                UsbManager.ACTION_USB_ACCESSORY_DETACHED -> accessory(intent)?.let { detach(key(it)) }
                else -> scan()
            }
        }
    }

    fun start(generation: Long) {
        if (generation <= 0 || closed) return // stable APK never requests USB permission
        handler.post {
            if (closed || runCatching { FipsNative.usbGeneration() }.getOrDefault(0) != generation) return@post
            policy.selectGeneration(generation)
            if (!registered) {
                val filter = IntentFilter(action).apply {
                    addAction(UsbManager.ACTION_USB_DEVICE_ATTACHED)
                    addAction(UsbManager.ACTION_USB_DEVICE_DETACHED)
                    addAction(UsbManager.ACTION_USB_ACCESSORY_ATTACHED)
                    addAction(UsbManager.ACTION_USB_ACCESSORY_DETACHED)
                }
                if (Build.VERSION.SDK_INT >= 33) app.registerReceiver(receiver, filter, Context.RECEIVER_NOT_EXPORTED)
                else app.registerReceiver(receiver, filter)
                registered = true
            }
            Log.i(TAG, "USB preview watching attachments for native generation $generation")
            scan() // also handles a cable connected before the node was ready
        }
    }

    fun pause() { handler.post { policy.selectGeneration(0) } }

    private fun detach(key: String) {
        policy.detached(key)
        pending.remove(key)?.intent?.cancel()
        // Native read/write failure closes the native-owned descriptor.
    }

    private fun scan() {
        if (closed || policy.generation <= 0) return
        val devices = usb.deviceList.values.filter(::isPhone)
        val accessories = usb.accessoryList.orEmpty().filter(::isFips)
        val attached = devices.map(::key).toSet() + accessories.map(::key)
        policy.retainAttached(attached)
        pending.keys.toList().filterNot { it in attached }.forEach { pending.remove(it)?.intent?.cancel() }
        for (device in devices) when (policy.next(key(device), usb.hasPermission(device))) {
            UsbAttachmentPolicy.Action.ASK -> ask(key(device)) { usb.requestPermission(device, it) }
            UsbAttachmentPolicy.Action.OPEN -> open(device)
            else -> Unit
        }
        for (accessory in accessories) when (policy.next(key(accessory), usb.hasPermission(accessory))) {
            UsbAttachmentPolicy.Action.ASK -> ask(key(accessory)) { usb.requestPermission(accessory, it) }
            UsbAttachmentPolicy.Action.OPEN -> open(accessory)
            else -> Unit
        }
    }

    private fun ask(key: String, request: (PendingIntent) -> Unit) {
        val generation = policy.generation
        val flags = PendingIntent.FLAG_UPDATE_CURRENT or if (Build.VERSION.SDK_INT >= 31) PendingIntent.FLAG_MUTABLE else 0
        val result = PendingIntent.getBroadcast(app, ++requestId,
            Intent(action).setPackage(app.packageName).putExtra("attachment", key).putExtra("generation", generation), flags)
        pending[key] = Permission(generation, result)
        runCatching { request(result) }.onFailure {
            pending.remove(key)?.intent?.cancel()
            policy.permissionResult(key, generation, false)
            Log.w(TAG, "USB permission request unavailable")
        }
    }

    private fun permissionResult(intent: Intent) {
        val key = intent.getStringExtra("attachment") ?: return
        val request = pending[key] ?: return
        if (intent.getLongExtra("generation", 0) != request.generation) return
        pending.remove(key)?.intent?.cancel()
        val granted = intent.getBooleanExtra(UsbManager.EXTRA_PERMISSION_GRANTED, false)
        policy.permissionResult(key, request.generation, granted)
        // A dialog can finish after a native restart. Clear that pending request,
        // then independently check current attachment, OS permission and native epoch.
        // Never use the old intent to authorize a descriptor for the replacement node.
        scan()
    }

    private fun epoch(): Long = policy.generation.takeIf {
        it > 0 && !closed && runCatching { FipsNative.usbGeneration() }.getOrDefault(0) == it
    } ?: 0

    private fun handOver(fd: Int, host: Boolean, generation: Long): Boolean = try {
        FipsNative.attachUsb(fd, host, generation) // owns fd even when false
    } catch (_: LinkageError) {
        ParcelFileDescriptor.adoptFd(fd).close() // JNI was never entered
        false
    }

    private fun open(device: UsbDevice) {
        val generation = epoch()
        if (generation == 0L || !usb.hasPermission(device) || usb.deviceList[device.deviceName] != device) return
        runCatching {
            val connection = usb.openDevice(device) ?: return@runCatching
            try {
                val owned = ParcelFileDescriptor.fromFd(connection.fileDescriptor)
                if (handOver(owned.detachFd(), true, generation)) {
                    policy.handed(key(device), generation)
                    Log.i(TAG, "USB host descriptor handed to native generation $generation")
                }
            } finally { connection.close() }
        }.onFailure { Log.w(TAG, "USB host attachment unavailable") }
    }

    private fun open(accessory: UsbAccessory) {
        val generation = epoch()
        if (generation == 0L || !usb.hasPermission(accessory) || accessory !in usb.accessoryList.orEmpty()) return
        runCatching {
            val owned = usb.openAccessory(accessory) ?: return@runCatching
            if (handOver(owned.detachFd(), false, generation)) {
                policy.handed(key(accessory), generation)
                Log.i(TAG, "USB accessory descriptor handed to native generation $generation")
            }
        }.onFailure { Log.w(TAG, "USB accessory attachment unavailable") }
    }

    override fun close() {
        closed = true
        handler.removeCallbacksAndMessages(null)
        handler.post {
            policy.selectGeneration(0)
            pending.values.forEach { it.intent.cancel() }; pending.clear()
            if (registered) { app.unregisterReceiver(receiver); registered = false }
        }
    }

    private fun key(device: UsbDevice) = "d:${device.deviceName}:${device.vendorId}:${device.productId}"
    private fun key(accessory: UsbAccessory) = "a:${accessory.manufacturer}:${accessory.model}:${accessory.version}"
    private fun isFips(accessory: UsbAccessory) = accessory.manufacturer == "FIPS" && accessory.model == "fips-link"
    private fun isPhone(device: UsbDevice): Boolean =
        (device.vendorId == 0x18d1 && device.productId in 0x2d00..0x2d05) ||
            (0 until device.interfaceCount).any {
                val i = device.getInterface(it)
                i.interfaceClass == 6 || (i.interfaceClass == 255 && i.interfaceSubclass == 66)
            }
    private fun device(intent: Intent): UsbDevice? = if (Build.VERSION.SDK_INT >= 33)
        intent.getParcelableExtra(UsbManager.EXTRA_DEVICE, UsbDevice::class.java)
    else { @Suppress("DEPRECATION") intent.getParcelableExtra(UsbManager.EXTRA_DEVICE) }
    private fun accessory(intent: Intent): UsbAccessory? = if (Build.VERSION.SDK_INT >= 33)
        intent.getParcelableExtra(UsbManager.EXTRA_ACCESSORY, UsbAccessory::class.java)
    else { @Suppress("DEPRECATION") intent.getParcelableExtra(UsbManager.EXTRA_ACCESSORY) }
    private companion object { const val TAG = "ArchyUsb" }
}
