package com.photonmeteor.photon_meteor

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.os.Build
import android.os.IBinder
import android.os.PowerManager
import android.util.Log

class ExportForegroundService : Service() {
    private var wakeLock: PowerManager.WakeLock? = null

    companion object {
        private const val TAG = "ExportFGS"
        private const val LEGACY_CHANNEL_ID_V1 = "photon_meteor_export_queue"
        private const val LEGACY_CHANNEL_ID_V2 = "photon_meteor_export_queue_v2"
        const val CHANNEL_ID = "photon_meteor_export_queue_v3"
        const val NOTIF_ID = 3601
        const val ACTION_UPDATE = "com.photonmeteor.EXPORT_UPDATE"
        const val ACTION_STOP = "com.photonmeteor.EXPORT_STOP"
        const val EXTRA_REMAINING = "remaining"
        const val EXTRA_TOTAL = "total"
        const val EXTRA_COMPLETED = "completed"
        const val EXTRA_TITLE = "title"
        const val EXTRA_BODY = "body"
        private const val WAKE_LOCK_TIMEOUT_MS = 30L * 60L * 1000L

        @Volatile
        private var isForegroundRunning: Boolean = false

        @Volatile
        private var activeInstance: ExportForegroundService? = null

        fun ensureChannel(context: Context) {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                val nm = context.getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
                for (legacyId in listOf(LEGACY_CHANNEL_ID_V1, LEGACY_CHANNEL_ID_V2)) {
                    try {
                        if (nm.getNotificationChannel(legacyId) != null) {
                            nm.deleteNotificationChannel(legacyId)
                        }
                    } catch (e: Exception) {
                        Log.w(TAG, "Failed to delete legacy channel $legacyId: ${e.message}")
                    }
                }
                if (nm.getNotificationChannel(CHANNEL_ID) == null) {
                    // Round 199: Keep regular/default importance WITHOUT nulling channel sound/vibration
                    // so Android 11+ / Samsung OneUI keeps the export notification in the regular
                    // notification section rather than demoting it to Silent/Minimized. Per-photo
                    // sound/vibration is prevented by setOnlyAlertOnce(true) + in-place updates.
                    val ch = NotificationChannel(
                        CHANNEL_ID,
                        "Export Queue",
                        NotificationManager.IMPORTANCE_DEFAULT,
                    ).apply {
                        setShowBadge(false)
                        lockscreenVisibility = Notification.VISIBILITY_PUBLIC
                    }
                    nm.createNotificationChannel(ch)
                }
            }
        }

        fun buildNotification(
            context: Context,
            title: String,
            body: String,
            total: Int = 0,
            completed: Int = 0,
        ): Notification {
            ensureChannel(context)
            val launchIntent = Intent(context, MainActivity::class.java).apply {
                flags = Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP
            }
            val piFlags = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.M) {
                PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
            } else {
                PendingIntent.FLAG_UPDATE_CURRENT
            }
            val pi = PendingIntent.getActivity(context, 0, launchIntent, piFlags)

            val builder = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                Notification.Builder(context, CHANNEL_ID)
            } else {
                @Suppress("DEPRECATION")
                Notification.Builder(context).setPriority(Notification.PRIORITY_DEFAULT)
            }
            builder
                .setContentTitle(title)
                .setContentText(body)
                .setSmallIcon(R.mipmap.ic_launcher)
                .setContentIntent(pi)
                .setCategory(Notification.CATEGORY_PROGRESS)
                .setVisibility(Notification.VISIBILITY_PUBLIC)
                .setOngoing(true)
                .setOnlyAlertOnce(true)
            if (total > 0) {
                val clampedDone = completed.coerceIn(0, total)
                builder.setProgress(total, clampedDone, false)
            }
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                builder.setForegroundServiceBehavior(Notification.FOREGROUND_SERVICE_IMMEDIATE)
            }
            return builder.build()
        }

        fun updateProgress(
            context: Context,
            remaining: Int,
            title: String,
            body: String,
            total: Int = 0,
            completed: Int = 0,
        ) {
            if (remaining <= 0) {
                stop(context)
                return
            }
            ensureChannel(context)

            // Round 199: When already running in foreground, update the notification directly
            // in-place and refresh the partial WakeLock without calling startForegroundService()
            // repeatedly from background (avoids Android 12+ background FGS restrictions and
            // guarantees zero per-photo re-alerting).
            val runningInst = activeInstance
            if (isForegroundRunning && runningInst != null) {
                runningInst.refreshWakeLock()
                try {
                    val nm = context.getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
                    nm.notify(NOTIF_ID, buildNotification(context, title, body, total, completed))
                    return
                } catch (e: Exception) {
                    Log.w(TAG, "In-place notification update failed, falling back to service start: ${e.message}")
                }
            }

            val intent = Intent(context, ExportForegroundService::class.java).apply {
                action = ACTION_UPDATE
                putExtra(EXTRA_REMAINING, remaining)
                putExtra(EXTRA_TOTAL, total)
                putExtra(EXTRA_COMPLETED, completed)
                putExtra(EXTRA_TITLE, title)
                putExtra(EXTRA_BODY, body)
            }
            try {
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                    context.startForegroundService(intent)
                } else {
                    context.startService(intent)
                }
            } catch (e: Exception) {
                Log.w(TAG, "startForegroundService failed, falling back to direct notify: ${e.message}")
                try {
                    val nm = context.getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
                    nm.notify(NOTIF_ID, buildNotification(context, title, body, total, completed))
                } catch (e2: Exception) {
                    Log.w(TAG, "Fallback notify failed: ${e2.message}")
                }
            }
        }

        fun stop(context: Context) {
            isForegroundRunning = false
            activeInstance?.releaseWakeLock()
            val intent = Intent(context, ExportForegroundService::class.java).apply {
                action = ACTION_STOP
            }
            try {
                context.stopService(intent)
            } catch (e: Exception) {
                Log.w(TAG, "stopService failed: ${e.message}")
            }
            try {
                val nm = context.getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
                nm.cancel(NOTIF_ID)
            } catch (e: Exception) {
                Log.w(TAG, "cancel notification failed: ${e.message}")
            }
        }
    }

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onCreate() {
        super.onCreate()
        activeInstance = this
        ensureChannel(this)
    }

    private fun refreshWakeLock() {
        try {
            if (wakeLock == null) {
                val pm = getSystemService(Context.POWER_SERVICE) as PowerManager
                wakeLock = pm.newWakeLock(
                    PowerManager.PARTIAL_WAKE_LOCK,
                    "PhotonMeteor:ExportWakeLock",
                ).apply {
                    setReferenceCounted(false)
                }
            }
            wakeLock?.acquire(WAKE_LOCK_TIMEOUT_MS)
        } catch (e: Exception) {
            Log.w(TAG, "Failed to acquire partial wake lock: ${e.message}")
        }
    }

    private fun releaseWakeLock() {
        try {
            val wl = wakeLock
            if (wl != null && wl.isHeld) {
                wl.release()
            }
        } catch (e: Exception) {
            Log.w(TAG, "Failed to release partial wake lock: ${e.message}")
        }
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        if (intent?.action == ACTION_STOP) {
            isForegroundRunning = false
            releaseWakeLock()
            stopForegroundCompat()
            stopSelf()
            return START_NOT_STICKY
        }
        val remaining = intent?.getIntExtra(EXTRA_REMAINING, 0) ?: 0
        if (remaining <= 0) {
            isForegroundRunning = false
            releaseWakeLock()
            stopForegroundCompat()
            stopSelf()
            return START_NOT_STICKY
        }
        val total = intent?.getIntExtra(EXTRA_TOTAL, 0) ?: 0
        val completed = intent?.getIntExtra(EXTRA_COMPLETED, 0) ?: 0
        val title = intent?.getStringExtra(EXTRA_TITLE) ?: "Photon Meteor"
        val body = intent?.getStringExtra(EXTRA_BODY) ?: "Remaining: $remaining"
        val notif = buildNotification(this, title, body, total, completed)
        refreshWakeLock()
        try {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                startForeground(NOTIF_ID, notif, ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC)
            } else {
                startForeground(NOTIF_ID, notif)
            }
            isForegroundRunning = true
        } catch (e: Exception) {
            Log.w(TAG, "startForeground failed: ${e.message}")
            isForegroundRunning = false
            try {
                val nm = getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
                nm.notify(NOTIF_ID, notif)
            } catch (e2: Exception) {
                Log.w(TAG, "Secondary notify failed: ${e2.message}")
            }
        }
        return START_NOT_STICKY
    }

    override fun onTimeout(startId: Int, fgsType: Int) {
        Log.w(TAG, "Foreground service dataSync timeout reached (startId=$startId, fgsType=$fgsType)")
        isForegroundRunning = false
        releaseWakeLock()
        stopForegroundCompat()
        stopSelf()
    }

    override fun onDestroy() {
        isForegroundRunning = false
        releaseWakeLock()
        if (activeInstance === this) {
            activeInstance = null
        }
        super.onDestroy()
    }

    private fun stopForegroundCompat() {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.N) {
            stopForeground(STOP_FOREGROUND_REMOVE)
        } else {
            @Suppress("DEPRECATION")
            stopForeground(true)
        }
    }
}
