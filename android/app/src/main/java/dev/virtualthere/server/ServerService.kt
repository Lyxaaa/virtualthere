package dev.virtualthere.server

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.graphics.drawable.Icon
import android.net.wifi.WifiManager
import android.os.Build
import android.os.IBinder
import android.os.PowerManager

/**
 * Foreground service (type connectedDevice) that keeps the process, and with it the native USB/IP
 * server, alive while the activity is closed.
 */
class ServerService : Service() {
    private var wakeLock: PowerManager.WakeLock? = null
    private var wifiLock: WifiManager.WifiLock? = null
    private val listener: () -> Unit = { updateNotification() }

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onCreate() {
        super.onCreate()
        ShareController.init(this)
        createChannel(this)
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        if (intent?.action == ACTION_STOP) {
            ShareController.prefs.serverWanted = false
            ShareController.stopServer()
            stopForegroundCompat()
            stopSelf()
            return START_NOT_STICKY
        }
        // Must be called promptly after startForegroundService (5 s limit).
        val n = buildNotification("Starting ...")
        if (Build.VERSION.SDK_INT >= 29) {
            startForeground(NOTIF_ID, n, ServiceInfo.FOREGROUND_SERVICE_TYPE_CONNECTED_DEVICE)
        } else {
            startForeground(NOTIF_ID, n)
        }
        ShareController.prefs.serverWanted = true
        acquireLocks()
        Thread({
            val err = ShareController.ensureServer()
            if (err.isEmpty()) ShareController.scanAndAutoShare()
            updateNotification()
        }, "vt-start").start()
        ShareController.removeListener(listener)
        ShareController.addListener(listener)
        // START_STICKY: if the system kills the process the service comes back with a null intent.
        return START_STICKY
    }

    override fun onDestroy() {
        ShareController.removeListener(listener)
        releaseLocks()
        super.onDestroy()
    }

    private fun stopForegroundCompat() {
        if (Build.VERSION.SDK_INT >= 24) stopForeground(STOP_FOREGROUND_REMOVE) else @Suppress("DEPRECATION") stopForeground(true)
    }

    private fun acquireLocks() {
        if (wakeLock == null) {
            val pm = getSystemService(Context.POWER_SERVICE) as PowerManager
            wakeLock = pm.newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "virtualthere:server").apply {
                setReferenceCounted(false)
                acquire()
            }
        }
        if (wifiLock == null) {
            val wm = applicationContext.getSystemService(Context.WIFI_SERVICE) as? WifiManager
            val mode = if (Build.VERSION.SDK_INT >= 29) WifiManager.WIFI_MODE_FULL_LOW_LATENCY else @Suppress("DEPRECATION") WifiManager.WIFI_MODE_FULL_HIGH_PERF
            wifiLock = wm?.createWifiLock(mode, "virtualthere:wifi")?.apply {
                setReferenceCounted(false)
                acquire()
            }
        }
    }

    private fun releaseLocks() {
        wakeLock?.let { if (it.isHeld) it.release() }
        wifiLock?.let { if (it.isHeld) it.release() }
        wakeLock = null
        wifiLock = null
    }

    private fun updateNotification() {
        val shared = ShareController.sharedBusids()
        val ips = Net.ipv4Addresses()
        val text = when {
            shared.isEmpty() -> "Waiting for a device to share (port ${ShareController.prefs.port})"
            else -> "Sharing ${shared.joinToString()} on ${ips.firstOrNull() ?: "?"}:${ShareController.prefs.port}"
        }
        val nm = getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
        nm.notify(NOTIF_ID, buildNotification(text))
    }

    private fun buildNotification(text: String): Notification {
        val open = PendingIntent.getActivity(
            this, 0, Intent(this, MainActivity::class.java), PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
        )
        val stop = PendingIntent.getService(
            this, 1, Intent(this, ServerService::class.java).setAction(ACTION_STOP),
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
        )
        val b = if (Build.VERSION.SDK_INT >= 26) Notification.Builder(this, CHANNEL_ID) else @Suppress("DEPRECATION") Notification.Builder(this)
        b.setSmallIcon(R.drawable.ic_notification)
            .setContentTitle("VirtualThere is running")
            .setContentText(text)
            .setContentIntent(open)
            .setOngoing(true)
            .addAction(
                Notification.Action.Builder(Icon.createWithResource(this, R.drawable.ic_notification), "Stop", stop).build(),
            )
        return b.build()
    }

    companion object {
        const val ACTION_START = "dev.virtualthere.server.START"
        const val ACTION_STOP = "dev.virtualthere.server.STOP"
        const val CHANNEL_ID = "server"
        const val NOTIF_ID = 1

        fun createChannel(ctx: Context) {
            if (Build.VERSION.SDK_INT >= 26) {
                val nm = ctx.getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
                nm.createNotificationChannel(
                    NotificationChannel(CHANNEL_ID, "USB sharing", NotificationManager.IMPORTANCE_LOW),
                )
            }
        }

        /**
         * Start the foreground service. Returns false when Android refuses (Android 12+ forbids
         * starting foreground services from the background, for example from some boot paths).
         */
        fun startSafely(ctx: Context): Boolean = try {
            val i = Intent(ctx, ServerService::class.java).setAction(ACTION_START)
            if (Build.VERSION.SDK_INT >= 26) ctx.startForegroundService(i) else ctx.startService(i)
            true
        } catch (e: Exception) {
            ShareController.log("Cannot start the service: ${e.javaClass.simpleName}: ${e.message}")
            false
        }
    }
}
