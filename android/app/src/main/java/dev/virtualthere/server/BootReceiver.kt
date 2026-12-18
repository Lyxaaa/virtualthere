package dev.virtualthere.server

import android.app.Notification
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.os.Build

/**
 * "Start on boot". Android 12+ restricts starting foreground services from the background; boot
 * completion is one of the exemptions for most service types, but vendors differ. If the start is
 * refused we post a notification that opens the app (opening the app starts the service).
 */
class BootReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        if (intent.action != Intent.ACTION_BOOT_COMPLETED && intent.action != Intent.ACTION_MY_PACKAGE_REPLACED) return
        ShareController.init(context)
        if (!ShareController.prefs.startOnBoot) return
        if (ServerService.startSafely(context)) return
        ServerService.createChannel(context)
        val open = PendingIntent.getActivity(
            context, 0, Intent(context, MainActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK),
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
        )
        val b = if (Build.VERSION.SDK_INT >= 26) Notification.Builder(context, ServerService.CHANNEL_ID) else @Suppress("DEPRECATION") Notification.Builder(context)
        val n = b.setSmallIcon(R.drawable.ic_notification)
            .setContentTitle("VirtualThere could not start by itself")
            .setContentText("Android blocked the background start. Open the app to start sharing.")
            .setContentIntent(open)
            .setAutoCancel(true)
            .build()
        (context.getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager).notify(2, n)
    }
}
