package com.bubaley.hearfolio.recording

import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.os.Build
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.os.PowerManager
import android.os.SystemClock
import android.util.Log
import androidx.core.app.NotificationCompat
import androidx.core.content.ContextCompat
import java.io.File
import java.util.Locale

// The microphone service releases its input as soon as the WAV is closed.
// Protect the independent Rust queue through encoding and archive commit.
// One quiet notification covers all pending saves, including consecutive stops.
class RecordingSaveService : Service() {
    companion object {
        private const val CHANNEL = "hearfolio-saves"
        private const val ID = 4105
        private const val LIMIT = 2 * 60 * 60 * 1000L

        fun begin(context: Context, source: File) {
            try {
                ContextCompat.startForegroundService(context.applicationContext,
                    Intent(context, RecordingSaveService::class.java).putExtra("source", source.path))
            } catch (error: Exception) {
                // Starting from the background can be denied. Rust still owns
                // the durable intent and will resume it on the next launch.
                Log.w("HearfolioRecording", "Save service unavailable", error)
            }
        }
    }

    private val pending = mutableMapOf<File, Long>()
    private val handler = Handler(Looper.getMainLooper())
    private var wake: PowerManager.WakeLock? = null
    private var latest = 0
    private val ru get() = Locale.getDefault().language == "ru"
    private val title get() = if (ru) "Сохранение аудио" else "Saving audio"

    override fun onCreate() {
        super.onCreate()
        if (Build.VERSION.SDK_INT >= 26) getSystemService(NotificationManager::class.java)
            .createNotificationChannel(NotificationChannel(CHANNEL, title, NotificationManager.IMPORTANCE_LOW))
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        latest = startId
        val open = PendingIntent.getActivity(this, ID, mainAppIntent(this),
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE)
        val note = NotificationCompat.Builder(this, CHANNEL).setSmallIcon(android.R.drawable.stat_notify_sync)
            .setContentTitle(title).setContentIntent(open).setOngoing(true).setOnlyAlertOnce(true)
            .setSilent(true).setProgress(0, 0, true).build()
        try {
            if (Build.VERSION.SDK_INT >= 29) startForeground(ID, note, ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC)
            else startForeground(ID, note)
            val file = File(requireNotNull(intent?.getStringExtra("source"))).canonicalFile
            require(file.path.startsWith(dataDir.canonicalPath + File.separator) && file.name.startsWith("hearfolio-recording-"))
            pending[file] = SystemClock.elapsedRealtime()
            if (wake == null) wake = getSystemService(PowerManager::class.java)
                .newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "Hearfolio:save").apply { acquire(LIMIT) }
            handler.removeCallbacks(checkQueue)
            handler.postDelayed(checkQueue, 1000)
        } catch (error: Exception) {
            Log.w("HearfolioRecording", "Save service unavailable", error)
            finish()
        }
        return START_NOT_STICKY
    }

    private val checkQueue = object : Runnable {
        override fun run() {
            val now = SystemClock.elapsedRealtime()
            pending.entries.removeAll { (source, started) ->
                // Allow the journal monitor to take ownership after a notification stop.
                val intent = File(source.parentFile, source.nameWithoutExtension + ".save.json")
                now - started >= LIMIT || (!intent.exists() && (!source.exists() || now - started >= 15_000))
            }
            if (pending.isEmpty()) finish() else handler.postDelayed(this, 1000)
        }
    }

    private fun finish() {
        handler.removeCallbacks(checkQueue)
        stopForeground(STOP_FOREGROUND_REMOVE)
        stopSelf(latest)
    }
    override fun onTimeout(startId: Int, fgsType: Int) { finish() }
    override fun onDestroy() {
        handler.removeCallbacks(checkQueue)
        if (wake?.isHeld == true) wake?.release()
        super.onDestroy()
    }
    override fun onBind(intent: Intent?): IBinder? = null
}
