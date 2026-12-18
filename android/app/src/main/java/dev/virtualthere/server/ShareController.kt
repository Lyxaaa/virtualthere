package dev.virtualthere.server

import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.hardware.usb.UsbDevice
import android.hardware.usb.UsbDeviceConnection
import android.hardware.usb.UsbManager
import android.os.Build
import android.os.Handler
import android.os.Looper
import org.json.JSONObject
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.Executors

/** What the UI shows for one USB device. */
enum class ShareState { IDLE, REQUESTING_PERMISSION, SHARED, DENIED, ERROR }

data class DeviceState(val state: ShareState, val busid: String? = null, val message: String? = null)

/**
 * Process-wide owner of the USB side: permission requests, UsbDeviceConnections, the exports in
 * the native server, auto-share on re-attach and detach handling.
 *
 * Lives in the process (not in an Activity) so it keeps working while the UI is closed; the
 * foreground service only keeps the process alive.
 */
object ShareController {
    const val ACTION_PERMISSION = "dev.virtualthere.server.USB_PERMISSION"

    private class Shared(val device: UsbDevice, val connection: UsbDeviceConnection, val busid: String)

    private enum class Purpose { SHARE, DIAGNOSE }

    private lateinit var app: Context
    private lateinit var usb: UsbManager
    lateinit var prefs: Prefs
        private set
    private var initialised = false

    private val worker = Executors.newSingleThreadExecutor { r -> Thread(r, "vt-usb").apply { isDaemon = true } }
    private val main = Handler(Looper.getMainLooper())

    private val shares = ConcurrentHashMap<String, Shared>()
    private val states = ConcurrentHashMap<String, DeviceState>()
    private val purposes = ConcurrentHashMap<String, Purpose>()
    private val busy = ConcurrentHashMap.newKeySet<String>()
    private val listeners = CopyOnWriteArrayList<() -> Unit>()

    @Volatile var diagnoseText: String = ""
        private set
    @Volatile var diagnoseFor: String = ""
        private set

    private val appLog = ArrayDeque<Pair<Long, String>>()

    @Synchronized
    fun log(msg: String) {
        if (appLog.size >= 100) appLog.removeFirst()
        appLog.addLast(System.currentTimeMillis() to msg)
        notifyChanged()
    }

    @Synchronized
    fun appLogLines(): List<Pair<Long, String>> = appLog.toList()

    fun addListener(l: () -> Unit) {
        listeners.add(l)
    }

    fun removeListener(l: () -> Unit) {
        listeners.remove(l)
    }

    private fun notifyChanged() {
        for (l in listeners) main.post { l() }
    }

    @Synchronized
    fun init(context: Context) {
        if (initialised) return
        app = context.applicationContext
        usb = app.getSystemService(Context.USB_SERVICE) as UsbManager
        prefs = Prefs(app)
        // System broadcasts: the exported flag is the right one for them.
        registerReceiver(attachDetach, IntentFilter().apply {
            addAction(UsbManager.ACTION_USB_DEVICE_ATTACHED)
            addAction(UsbManager.ACTION_USB_DEVICE_DETACHED)
        }, exported = true)
        // Our own PendingIntent is delivered by the system on behalf of this app.
        registerReceiver(permissionResult, IntentFilter(ACTION_PERMISSION), exported = false)
        initialised = true
    }

    private fun registerReceiver(r: BroadcastReceiver, f: IntentFilter, exported: Boolean) {
        if (Build.VERSION.SDK_INT >= 33) {
            app.registerReceiver(r, f, if (exported) Context.RECEIVER_EXPORTED else Context.RECEIVER_NOT_EXPORTED)
        } else {
            app.registerReceiver(r, f)
        }
    }

    // ---- queries -------------------------------------------------------------------------

    fun hasUsbHost(): Boolean = app.packageManager.hasSystemFeature("android.hardware.usb.host")

    fun devices(): List<UsbDevice> = usb.deviceList.values.sortedBy { it.deviceName }

    fun key(d: UsbDevice): String = "%04x:%04x".format(d.vendorId, d.productId)

    fun label(d: UsbDevice): String {
        val name = listOfNotNull(d.manufacturerName, d.productName).joinToString(" ").trim()
        return name.ifEmpty { "USB device ${key(d)}" }
    }

    fun stateOf(d: UsbDevice): DeviceState = states[d.deviceName] ?: DeviceState(ShareState.IDLE)

    fun isShared(d: UsbDevice): Boolean = shares.containsKey(d.deviceName)

    fun sharedBusids(): List<String> = shares.values.map { it.busid }

    fun isAuto(d: UsbDevice): Boolean = prefs.isAuto(key(d))

    fun setAuto(d: UsbDevice, on: Boolean) {
        prefs.setAuto(key(d), on)
        notifyChanged()
    }

    // ---- server ----------------------------------------------------------------------------

    /** Start the native server if it is not running with the current settings. */
    fun ensureServer(): String {
        val r = try {
            Native.start(prefs.port, prefs.allow)
        } catch (t: Throwable) { // UnsatisfiedLinkError when the .so does not match this device
            "error: native library unavailable: ${t.javaClass.simpleName}: ${t.message}"
        }
        if (r.isNotEmpty()) log("Server start failed: $r") else log("Server listening on port ${prefs.port}")
        return r
    }

    /** True when the native server is up (false if the library cannot be used at all). */
    fun serverRunning(): Boolean = try {
        JSONObject(Native.statusJson()).optBoolean("running", false)
    } catch (t: Throwable) {
        false
    }

    fun stopServer() {
        for (s in shares.values.toList()) unshareInternal(s.device)
        try {
            Native.stop()
        } catch (_: Throwable) {
        }
        log("Server stopped")
    }

    /** Called once the native server is up: share every attached device marked auto. */
    fun scanAndAutoShare() {
        for (d in devices()) {
            if (isAuto(d) && !isShared(d)) share(d, fromUser = false)
        }
        notifyChanged()
    }

    // ---- share / unshare -------------------------------------------------------------------

    /** Share a device: asks for USB permission first when needed. */
    fun share(d: UsbDevice, fromUser: Boolean) {
        if (fromUser) prefs.setAuto(key(d), true)
        if (isShared(d)) return
        purposes[d.deviceName] = Purpose.SHARE
        if (usb.hasPermission(d)) {
            openAndExport(d)
        } else {
            requestPermission(d)
        }
    }

    fun unshare(d: UsbDevice, fromUser: Boolean) {
        if (fromUser) prefs.setAuto(key(d), false)
        worker.execute { unshareInternal(d) }
    }

    private fun requestPermission(d: UsbDevice) {
        states[d.deviceName] = DeviceState(ShareState.REQUESTING_PERMISSION)
        log("Asking for USB permission for ${label(d)}")
        // The system fills EXTRA_DEVICE / EXTRA_PERMISSION_GRANTED into this intent, so it must be
        // mutable on Android 12+; it is explicit (package set), which Android 14 requires.
        val flags = PendingIntent.FLAG_UPDATE_CURRENT or
            (if (Build.VERSION.SDK_INT >= 31) PendingIntent.FLAG_MUTABLE else 0)
        val pi = PendingIntent.getBroadcast(app, 0, Intent(ACTION_PERMISSION).setPackage(app.packageName), flags)
        try {
            usb.requestPermission(d, pi)
        } catch (e: Exception) {
            states[d.deviceName] = DeviceState(ShareState.ERROR, message = "requestPermission: ${e.message}")
            log("requestPermission failed: ${e.javaClass.simpleName}: ${e.message}")
        }
        notifyChanged()
    }

    private fun openAndExport(d: UsbDevice) {
        if (!busy.add(d.deviceName)) return
        worker.execute {
            try {
                if (shares.containsKey(d.deviceName)) return@execute
                val conn = usb.openDevice(d)
                if (conn == null) {
                    fail(d, "openDevice returned null (permission revoked or device gone)")
                    return@execute
                }
                val busid = Native.addDevice(conn.fileDescriptor, label(d))
                if (busid.startsWith("error:")) {
                    conn.close()
                    fail(d, busid.removePrefix("error:").trim())
                    return@execute
                }
                shares[d.deviceName] = Shared(d, conn, busid)
                states[d.deviceName] = DeviceState(ShareState.SHARED, busid)
                log("Sharing ${label(d)} as busid $busid")
            } finally {
                busy.remove(d.deviceName)
                notifyChanged()
            }
        }
    }

    private fun fail(d: UsbDevice, msg: String) {
        states[d.deviceName] = DeviceState(ShareState.ERROR, message = msg)
        log("Cannot share ${label(d)}: $msg")
    }

    private fun unshareInternal(d: UsbDevice) {
        val s = shares.remove(d.deviceName)
        if (s != null) {
            Native.removeDevice(s.busid)
            try {
                s.connection.close()
            } catch (_: Exception) {
            }
            log("Stopped sharing ${label(d)} (busid ${s.busid})")
        }
        states.remove(d.deviceName)
        notifyChanged()
    }

    // ---- diagnose --------------------------------------------------------------------------

    /** Run the ioctl self test on a device that is not shared. */
    fun diagnose(d: UsbDevice, setAlt0: Boolean) {
        if (isShared(d)) {
            diagnoseFor = d.deviceName
            diagnoseText = "Stop sharing this device first: diagnose claims the interfaces itself."
            notifyChanged()
            return
        }
        purposes[d.deviceName] = Purpose.DIAGNOSE
        if (usb.hasPermission(d)) runDiagnose(d, setAlt0) else requestPermission(d)
    }

    private fun runDiagnose(d: UsbDevice, setAlt0: Boolean = false) {
        diagnoseFor = d.deviceName
        diagnoseText = "Running diagnose on ${label(d)} ..."
        notifyChanged()
        worker.execute {
            val conn = usb.openDevice(d)
            val text = if (conn == null) {
                "openDevice returned null: USB permission missing or device gone."
            } else {
                try {
                    val json = Native.diagnoseWith(conn.fileDescriptor, setAlt0)
                    header(d) + "\n" + pretty(json)
                } finally {
                    conn.close()
                }
            }
            diagnoseText = text
            // Also to logcat, so `adb logcat -d -s VirtualThere` captures the whole report.
            for (line in text.lineSequence()) android.util.Log.i("VirtualThere", "diag: $line")
            log("Diagnose finished for ${label(d)}")
            notifyChanged()
        }
    }

    private fun header(d: UsbDevice): String = buildString {
        append("Device: ${label(d)} (${key(d)}) at ${d.deviceName}\n")
        append("Android ${Build.VERSION.RELEASE} (API ${Build.VERSION.SDK_INT}), ")
        append("${Build.MANUFACTURER} ${Build.MODEL}, ABI ${Build.SUPPORTED_ABIS.joinToString()}\n")
        append("USB host feature: ${hasUsbHost()}\n")
    }

    private fun pretty(json: String): String = try {
        JSONObject(json).toString(2)
    } catch (_: Exception) {
        json
    }

    // ---- broadcasts ------------------------------------------------------------------------

    private fun deviceExtra(i: Intent): UsbDevice? =
        if (Build.VERSION.SDK_INT >= 33) {
            i.getParcelableExtra(UsbManager.EXTRA_DEVICE, UsbDevice::class.java)
        } else {
            @Suppress("DEPRECATION")
            i.getParcelableExtra(UsbManager.EXTRA_DEVICE)
        }

    /** A device appeared (broadcast, or the activity was launched by the attach intent filter). */
    fun onAttached(d: UsbDevice) {
        log("USB attached: ${label(d)} (${key(d)}) at ${d.deviceName}")
        if (isAuto(d) && !isShared(d) && serverRunning()) share(d, fromUser = false)
        notifyChanged()
    }

    /** A device disappeared: stop exporting it. The busid stays reserved for its identity. */
    fun onDetached(d: UsbDevice) {
        log("USB detached: ${key(d)} at ${d.deviceName}")
        worker.execute { unshareInternal(d) }
        if (diagnoseFor == d.deviceName) diagnoseFor = ""
    }

    private val attachDetach = object : BroadcastReceiver() {
        override fun onReceive(context: Context, intent: Intent) {
            val d = deviceExtra(intent) ?: return
            when (intent.action) {
                UsbManager.ACTION_USB_DEVICE_ATTACHED -> onAttached(d)
                UsbManager.ACTION_USB_DEVICE_DETACHED -> onDetached(d)
            }
        }
    }

    private val permissionResult = object : BroadcastReceiver() {
        override fun onReceive(context: Context, intent: Intent) {
            val d = deviceExtra(intent) ?: return
            val granted = intent.getBooleanExtra(UsbManager.EXTRA_PERMISSION_GRANTED, false)
            if (!granted) {
                states[d.deviceName] = DeviceState(ShareState.DENIED, message = "USB permission denied")
                log("USB permission denied for ${label(d)}; press Share to ask again")
                notifyChanged()
                return
            }
            log("USB permission granted for ${label(d)}")
            states.remove(d.deviceName)
            when (purposes.remove(d.deviceName) ?: Purpose.SHARE) {
                Purpose.SHARE -> openAndExport(d)
                Purpose.DIAGNOSE -> runDiagnose(d)
            }
        }
    }
}
