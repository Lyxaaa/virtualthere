package dev.virtualthere.server

import android.Manifest
import android.app.Activity
import android.content.Intent
import android.content.pm.PackageManager
import android.graphics.Typeface
import android.hardware.usb.UsbDevice
import android.hardware.usb.UsbManager
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.text.InputType
import android.util.TypedValue
import android.view.Gravity
import android.view.View
import android.view.ViewGroup
import android.widget.Button
import android.widget.EditText
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import org.json.JSONObject
import java.text.SimpleDateFormat
import java.util.Date
import java.util.Locale

/**
 * One screen, built in code, usable with a TV remote: everything that acts is a focusable Button
 * with a visible focus highlight; the list is rebuilt only when its content changes so focus is
 * never lost while the status refreshes every second.
 */
class MainActivity : Activity() {
    private val ui = Handler(Looper.getMainLooper())

    private lateinit var statusView: TextView
    private lateinit var usbHostView: TextView
    private lateinit var addrView: TextView
    private lateinit var clientView: TextView
    private lateinit var cmdView: TextView
    private lateinit var devicesBox: LinearLayout
    private lateinit var diagView: TextView
    private lateinit var logView: TextView
    private lateinit var serverButton: Button
    private lateinit var bootButton: Button
    private lateinit var allowEdit: EditText

    private var lastDevicesSig = ""
    private var lastDiagSig = ""
    private val listener: () -> Unit = { refresh() }
    private val tick = object : Runnable {
        override fun run() {
            refresh()
            ui.postDelayed(this, 1000)
        }
    }

    // ---- lifecycle -------------------------------------------------------------------------

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        ShareController.init(this)
        setContentView(buildUi())
        if (Build.VERSION.SDK_INT >= 33 &&
            checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED
        ) {
            requestPermissions(arrayOf(Manifest.permission.POST_NOTIFICATIONS), 1)
        }
        if (ShareController.prefs.serverWanted && !ServerService.startSafely(this)) {
            // Fallback: run the server inside this process; it lasts as long as the process does.
            Thread({
                if (ShareController.ensureServer().isEmpty()) ShareController.scanAndAutoShare()
            }, "vt-start").start()
        }
        handleIntent(intent)
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        setIntent(intent)
        handleIntent(intent)
    }

    /** Launched by USB_DEVICE_ATTACHED: the system already gave us permission for that device. */
    private fun handleIntent(i: Intent?) {
        if (i?.action != UsbManager.ACTION_USB_DEVICE_ATTACHED) return
        val d: UsbDevice? = if (Build.VERSION.SDK_INT >= 33) {
            i.getParcelableExtra(UsbManager.EXTRA_DEVICE, UsbDevice::class.java)
        } else {
            @Suppress("DEPRECATION")
            i.getParcelableExtra(UsbManager.EXTRA_DEVICE)
        }
        if (d != null) ShareController.onAttached(d)
    }

    override fun onResume() {
        super.onResume()
        ShareController.addListener(listener)
        ui.post(tick)
    }

    override fun onPause() {
        ShareController.prefs.allow = allowEdit.text.toString()
        ui.removeCallbacks(tick)
        ShareController.removeListener(listener)
        super.onPause()
    }

    // ---- view building ---------------------------------------------------------------------

    private fun dp(v: Int): Int = TypedValue.applyDimension(
        TypedValue.COMPLEX_UNIT_DIP, v.toFloat(), resources.displayMetrics,
    ).toInt()

    private fun text(size: Float = 16f, color: Int = 0xFFE5E7EB.toInt(), bold: Boolean = false, mono: Boolean = false): TextView =
        TextView(this).apply {
            setTextSize(TypedValue.COMPLEX_UNIT_SP, size)
            setTextColor(color)
            if (bold) setTypeface(typeface, Typeface.BOLD)
            if (mono) typeface = Typeface.MONOSPACE
        }

    private fun heading(s: String): TextView = text(20f, 0xFFFFFFFF.toInt(), bold = true).apply {
        setPadding(0, dp(20), 0, dp(6))
        this.text = s
    }

    private fun button(label: String, tag: String, onClick: () -> Unit): Button = Button(this).apply {
        text = label
        this.tag = tag
        isAllCaps = false
        setTextSize(TypedValue.COMPLEX_UNIT_SP, 16f)
        setTextColor(0xFFFFFFFF.toInt())
        setBackgroundResource(R.drawable.btn_bg)
        isFocusable = true
        isFocusableInTouchMode = false
        setPadding(dp(18), dp(10), dp(18), dp(10))
        layoutParams = LinearLayout.LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT)
            .apply { setMargins(0, dp(4), dp(10), dp(4)) }
        setOnClickListener { onClick() }
    }

    private fun buildUi(): View {
        val col = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            // Generous side padding: TVs overscan.
            setPadding(dp(48), dp(28), dp(48), dp(40))
        }
        col.addView(text(28f, 0xFFFFFFFF.toInt(), bold = true).apply { text = "VirtualThere Server" })
        statusView = text(18f).also { col.addView(it) }
        usbHostView = text(14f, 0xFFFBBF24.toInt()).also { col.addView(it) }

        val serverRow = LinearLayout(this).apply { orientation = LinearLayout.HORIZONTAL }
        serverButton = button("Stop server", "server") { toggleServer() }
        bootButton = button("", "boot") { toggleBoot() }
        serverRow.addView(serverButton)
        serverRow.addView(bootButton)
        col.addView(serverRow)

        col.addView(heading("This box"))
        addrView = text(18f, mono = true).also { col.addView(it) }
        clientView = text(16f).apply { setPadding(0, dp(6), 0, 0) }.also { col.addView(it) }

        col.addView(heading("On the Windows PC (usbip-win2)"))
        cmdView = text(16f, 0xFF93C5FD.toInt(), mono = true).apply {
            setBackgroundResource(R.drawable.card_bg)
            setPadding(dp(16), dp(12), dp(16), dp(12))
        }.also { col.addView(it) }

        col.addView(heading("USB devices"))
        devicesBox = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }
        col.addView(devicesBox)

        col.addView(heading("Diagnose result"))
        diagView = text(13f, mono = true).apply {
            setBackgroundResource(R.drawable.card_bg)
            setPadding(dp(16), dp(12), dp(16), dp(12))
            isFocusable = true
        }.also { col.addView(it) }

        col.addView(heading("Settings"))
        col.addView(text(14f, 0xFF9CA3AF.toInt()).apply {
            text = "Allowed client networks (CIDR, comma separated; empty = whole LAN). Applies after restarting the server."
        })
        allowEdit = EditText(this).apply {
            setText(ShareController.prefs.allow)
            hint = "192.168.1.0/24"
            setTextColor(0xFFFFFFFF.toInt())
            setHintTextColor(0xFF6B7280.toInt())
            inputType = InputType.TYPE_CLASS_TEXT
            isSingleLine = true
            setOnFocusChangeListener { _, focused -> if (!focused) ShareController.prefs.allow = text.toString() }
        }.also { col.addView(it) }

        col.addView(heading("Log"))
        logView = text(12f, 0xFFD1D5DB.toInt(), mono = true).apply {
            setBackgroundResource(R.drawable.card_bg)
            setPadding(dp(16), dp(12), dp(16), dp(12))
            isFocusable = true
        }.also { col.addView(it) }

        return ScrollView(this).apply {
            setBackgroundColor(0xFF111827.toInt())
            isFillViewport = true
            addView(col)
        }
    }

    // ---- actions ---------------------------------------------------------------------------

    private fun toggleServer() {
        ShareController.prefs.allow = allowEdit.text.toString()
        if (ShareController.serverRunning()) {
            startService(Intent(this, ServerService::class.java).setAction(ServerService.ACTION_STOP))
            ShareController.prefs.serverWanted = false
            // Also stop in-process in case the service was never started.
            Thread({ ShareController.stopServer(); ui.post { refresh() } }, "vt-stop").start()
        } else {
            ShareController.prefs.serverWanted = true
            if (!ServerService.startSafely(this)) {
                Thread({
                    if (ShareController.ensureServer().isEmpty()) ShareController.scanAndAutoShare()
                }, "vt-start").start()
            }
        }
    }

    private fun toggleBoot() {
        val p = ShareController.prefs
        p.startOnBoot = !p.startOnBoot
        refresh()
    }

    // ---- refresh ---------------------------------------------------------------------------

    private fun refresh() {
        val status = try {
            JSONObject(Native.statusJson())
        } catch (e: Throwable) {
            JSONObject().put("error", "${e.javaClass.simpleName}: ${e.message}")
        }
        val running = status.optBoolean("running", false)
        val port = ShareController.prefs.port
        val err = listOf(status.optString("run_error", ""), status.optString("last_error", "")).firstOrNull {
            it.isNotBlank() && it != "null"
        }
        statusView.text = when {
            running -> "Server running on port $port"
            status.has("error") -> "Native library error: ${status.optString("error")}"
            else -> "Server stopped" + (err?.let { "  ($it)" } ?: "")
        }
        usbHostView.text = if (ShareController.hasUsbHost()) "" else
            "This device does not declare USB host support (android.hardware.usb.host). " +
                "Sharing may still work if the port is a host port; use Diagnose to find out."
        serverButton.text = if (running) "Stop server" else "Start server"
        bootButton.text = "Start on boot: " + if (ShareController.prefs.startOnBoot) "ON" else "OFF"

        val ips = Net.ipv4Addresses()
        addrView.text = if (ips.isEmpty()) "No network address (is Ethernet/Wi-Fi connected?)"
        else ips.joinToString("\n") { "$it : $port" }

        val exports = status.optJSONArray("exports")
        val attached = ArrayList<String>()
        if (exports != null) {
            for (i in 0 until exports.length()) {
                val e = exports.getJSONObject(i)
                val a = e.optString("attached_to", "")
                if (a.isNotEmpty() && a != "null") attached.add("$a  (busid ${e.optString("busid")})")
            }
        }
        clientView.text = if (attached.isEmpty()) "Attached client: none" else "Attached client: " + attached.joinToString(", ")

        val ip = ips.firstOrNull() ?: "<box-ip>"
        val busids = ShareController.sharedBusids().sorted()
        cmdView.text = buildString {
            append("Setup kit (PowerShell, keeps it attached):\n")
            append(".\\Connect-VirtualThere.ps1 -Box $ip -Watch\n\n")
            append("Or by hand (usbip.exe):\n")
            append("usbip.exe list -r $ip")
            if (busids.isEmpty()) append("\n(share a device below to get its attach command)")
            for (b in busids) append("\nusbip.exe attach -r $ip -b $b")
        }

        refreshDevices()
        val diag = ShareController.diagnoseText
        diagView.text = if (diag.isEmpty()) "Press Diagnose on a device that is not shared." else diag
        logView.text = mergedLog(status)
    }

    private fun mergedLog(status: JSONObject): String {
        val fmt = SimpleDateFormat("HH:mm:ss", Locale.US)
        val lines = ArrayList<Pair<Long, String>>()
        val arr = status.optJSONArray("logs")
        if (arr != null) {
            for (i in 0 until arr.length()) {
                val o = arr.getJSONObject(i)
                lines.add(o.optLong("t") to "${o.optString("level").padEnd(5)} ${o.optString("msg")}")
            }
        }
        for ((t, m) in ShareController.appLogLines()) lines.add(t to "APP   $m")
        lines.sortBy { it.first }
        val last = lines.takeLast(80)
        return if (last.isEmpty()) "(no log lines yet)" else last.joinToString("\n") { "${fmt.format(Date(it.first))} ${it.second}" }
    }

    private fun refreshDevices() {
        val devices = ShareController.devices()
        val sig = buildString {
            for (d in devices) {
                val st = ShareController.stateOf(d)
                append(d.deviceName).append('|').append(st.state).append('|').append(st.busid).append('|')
                append(st.message).append('|').append(ShareController.isAuto(d)).append(';')
            }
        }
        if (sig == lastDevicesSig) return
        lastDevicesSig = sig
        val focusedTag = currentFocus?.tag
        devicesBox.removeAllViews()
        if (devices.isEmpty()) {
            devicesBox.addView(text(16f, 0xFF9CA3AF.toInt()).apply {
                text = "No USB device attached. Plug the Xbox Wireless Adapter into a USB port of this box."
            })
        }
        for (d in devices) devicesBox.addView(deviceRow(d))
        if (focusedTag != null) devicesBox.findViewWithTag<View>(focusedTag)?.requestFocus()
    }

    private fun deviceRow(d: UsbDevice): View {
        val st = ShareController.stateOf(d)
        val card = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setBackgroundResource(R.drawable.card_bg)
            setPadding(dp(16), dp(12), dp(16), dp(8))
            layoutParams = LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT)
                .apply { setMargins(0, 0, 0, dp(10)) }
        }
        card.addView(text(18f, 0xFFFFFFFF.toInt(), bold = true).apply {
            text = "${ShareController.key(d)}   ${ShareController.label(d)}"
        })
        val statusLine = when (st.state) {
            ShareState.SHARED -> "Shared as busid ${st.busid}"
            ShareState.REQUESTING_PERMISSION -> "Waiting for USB permission: answer the dialog with the remote and tick \"Use by default for this USB device\" so Android grants it again after the adapter re-enumerates"
            ShareState.DENIED -> "USB permission denied. Press Share to ask again and choose OK (tick \"Use by default for this USB device\")."
            ShareState.ERROR -> "Error: ${st.message}"
            ShareState.IDLE -> "Not shared"
        }
        card.addView(text(15f, 0xFF9CA3AF.toInt()).apply { text = "${d.deviceName}   $statusLine" })

        val row = LinearLayout(this).apply { orientation = LinearLayout.HORIZONTAL }
        val shared = st.state == ShareState.SHARED
        row.addView(button(if (shared) "Stop" else "Share", "share:${d.deviceName}") {
            if (shared) ShareController.unshare(d, fromUser = true) else ShareController.share(d, fromUser = true)
        })
        row.addView(button("Auto: " + if (ShareController.isAuto(d)) "ON" else "OFF", "auto:${d.deviceName}") {
            ShareController.setAuto(d, !ShareController.isAuto(d))
        })
        row.addView(button("Diagnose", "diag:${d.deviceName}") { ShareController.diagnose(d, setAlt0 = false) })
        row.addView(button("Diagnose + alt 0", "diag0:${d.deviceName}") { ShareController.diagnose(d, setAlt0 = true) })
        card.addView(row)
        return card
    }
}
