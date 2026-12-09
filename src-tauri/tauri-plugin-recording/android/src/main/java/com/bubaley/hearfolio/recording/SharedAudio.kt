package com.bubaley.hearfolio.recording

import android.content.ContentResolver
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.Parcelable
import android.provider.OpenableColumns
import android.util.Log
import android.webkit.MimeTypeMap
import androidx.appcompat.app.AppCompatActivity
import java.io.File
import java.io.IOException
import java.lang.ref.WeakReference
import java.util.UUID
import java.util.concurrent.Executors

// Audio shared into Hearfolio from another app (ACTION_SEND / SEND_MULTIPLE).
// The sender's URI grant lasts only as long as the receiving Activity, so each
// file is copied into private storage right away. The directory itself is the
// list of shared files waiting for import: it survives a WebView reload and a
// process restart. The WebView reads it with `takeSharedAudio`, imports each
// file through the ordinary import path and releases the copy afterwards.
//
// Layout of hearfolio-shared/: `<uuid>.<ext>` is a finished copy, `<uuid>.name`
// its display name, `<uuid>.<ext>.part` a copy in progress.
object SharedAudio {
    data class Item(val path: String, val name: String)
    private const val TAG = "HearfolioShare"
    private const val DIRECTORY = "hearfolio-shared"
    private const val PART = ".part"
    private const val NAME = ".name"
    private const val STALE_MILLIS = 2 * 24 * 60 * 60 * 1000L
    // Room left for everything else on the device after the copy and the import.
    internal const val SPACE_MARGIN = 64L * 1024 * 1024
    // Marks a share Intent as handled. Activity recreation, onResume after
    // onNewIntent and load() on a cold start all see the same Intent again.
    private const val HANDLED = "hearfolio.shared.handled"
    private const val STATE_KEY = "hearfolio.shared"
    private val supported = setOf("m4a", "mp3", "wav", "mp4", "aac", "flac", "ogg")
    private val copier = Executors.newSingleThreadExecutor()
    private val failed = mutableListOf<String>()
    private var copying = 0
    // A share whose extras cannot even be read (so it cannot be marked) is reported once.
    private var broken: WeakReference<Intent>? = null

    private class NoSpace : IOException("No space for the shared file")

    fun directory(context: Context) = File(context.filesDir, DIRECTORY)

    /** Finished copies waiting for import, oldest first; plus copies in progress and new errors. */
    fun take(context: Context): Triple<List<Item>, Int, List<String>> {
        val items = pending(context)
        synchronized(this) {
            val result = Triple(items, copying, failed.toList())
            failed.clear()
            return result
        }
    }

    private fun pending(context: Context): List<Item> {
        val files = directory(context).listFiles() ?: return emptyList()
        return files.filter { it.isFile && it.extension.lowercase() in supported }
            .sortedBy { it.lastModified() }
            .map { file ->
                val name = try { nameFile(file).takeIf { it.isFile }?.readText()?.trim()?.takeIf { it.isNotEmpty() } } catch (_: Exception) { null }
                Item(file.path, name ?: "Audio.${file.extension.lowercase()}")
            }
    }

    private fun nameFile(file: File) = File(file.parentFile, file.name.substringBefore('.') + NAME)

    /** Removes a copy once it was imported (or refused); only files of this directory. */
    fun release(context: Context, path: String): Boolean {
        val file = File(path).canonicalFile
        if (file.parentFile != directory(context).canonicalFile || file.extension.lowercase() !in supported) return false
        nameFile(file).delete()
        return file.delete() || !file.exists()
    }

    /** Copies interrupted by a previous process and files nobody imported for days. */
    fun cleanUp(context: Context) {
        val app = context.applicationContext
        // On the copier: never races a copy in progress.
        copier.execute {
            try {
                val now = System.currentTimeMillis()
                val files = directory(app).listFiles() ?: return@execute
                for (file in files) {
                    val stale = now - file.lastModified() > STALE_MILLIS
                    when {
                        file.name.endsWith(PART) -> file.delete()
                        file.name.endsWith(NAME) -> if (stale || files.none { it != file && it.name.substringBefore('.') == file.name.substringBefore('.') }) file.delete()
                        stale -> { nameFile(file).delete(); file.delete() }
                    }
                }
            } catch (failure: Exception) { Log.e(TAG, "Shared audio clean-up failed", failure) }
        }
    }

    /**
     * Keeps the handled mark across an Activity the system recreates in a live
     * process: Android hands the recreated Activity the original Intent again,
     * without extras added locally. Returns false while the saved state is not
     * restored yet (onResume follows and calls again).
     */
    fun rememberAcrossRecreation(activity: AppCompatActivity): Boolean {
        val registry = activity.savedStateRegistry
        if (!registry.isRestored) return false
        try {
            if (registry.consumeRestoredStateForKey(STATE_KEY)?.getBoolean(HANDLED) == true) activity.intent?.putExtra(HANDLED, true)
        } catch (failure: Exception) { Log.w(TAG, "Shared audio state was not restored", failure) }
        try {
            registry.registerSavedStateProvider(STATE_KEY) {
                Bundle().apply { putBoolean(HANDLED, try { activity.intent?.getBooleanExtra(HANDLED, false) == true } catch (_: Exception) { false }) }
            }
        } catch (_: IllegalArgumentException) { /* Registered on an earlier resume of this Activity. */ }
        return true
    }

    /** Never throws: a malformed share must not crash the app. */
    fun handle(context: Context, intent: Intent?) {
        if (intent == null) return
        try {
            if (intent.action != Intent.ACTION_SEND && intent.action != Intent.ACTION_SEND_MULTIPLE) return
            // Reopened from Recents after the process died: Android replays the old share.
            if (intent.flags and Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY != 0) return
            if (broken?.get() === intent) return
            if (intent.getBooleanExtra(HANDLED, false)) return
            // Marked first: whatever happens next, this share is not taken twice.
            intent.putExtra(HANDLED, true)
            val uris = streams(intent).distinct()
            val app = context.applicationContext
            if (uris.isEmpty()) { synchronized(this) { failed += "errors.audioRead" }; return }
            val type = intent.type
            synchronized(this) { copying += uris.size }
            for (uri in uris) copier.execute { copy(app, uri, type) }
        } catch (failure: Exception) {
            Log.e(TAG, "Shared audio intent could not be read", failure)
            broken = WeakReference(intent)
            synchronized(this) { failed += "errors.audioRead" }
        }
    }

    @Suppress("DEPRECATION")
    private fun streams(intent: Intent): List<Uri> {
        val found = mutableListOf<Uri>()
        // Below API 33 the extra is not type-checked: a sender may put anything there.
        try {
            if (intent.action == Intent.ACTION_SEND) {
                val value: Any? = if (Build.VERSION.SDK_INT >= 33) intent.getParcelableExtra(Intent.EXTRA_STREAM, Uri::class.java) else intent.getParcelableExtra<Parcelable>(Intent.EXTRA_STREAM)
                (value as? Uri)?.let { found += it }
            } else {
                val list: List<Any?>? = if (Build.VERSION.SDK_INT >= 33) intent.getParcelableArrayListExtra(Intent.EXTRA_STREAM, Uri::class.java) else intent.getParcelableArrayListExtra<Parcelable>(Intent.EXTRA_STREAM)
                list?.forEach { (it as? Uri)?.let { uri -> found += uri } }
            }
        } catch (failure: Exception) { Log.w(TAG, "Shared stream extra is malformed", failure) }
        // Some senders only fill ClipData.
        if (found.isEmpty()) try {
            val clip = intent.clipData
            if (clip != null) for (index in 0 until clip.itemCount) clip.getItemAt(index)?.uri?.let { found += it }
        } catch (failure: Exception) { Log.w(TAG, "Shared clip data is malformed", failure) }
        return found.filter { it.scheme == ContentResolver.SCHEME_CONTENT }
    }

    /** Our own providers expose private files: a share must never make us import them. */
    internal fun isOwnAuthority(authority: String?, packageName: String): Boolean =
        authority.isNullOrEmpty() || authority.split(';').any { it == packageName || it.startsWith("$packageName.") }

    @Suppress("DEPRECATION")
    private fun isOwnProvider(context: Context, uri: Uri): Boolean {
        val authority = uri.authority
        if (isOwnAuthority(authority, context.packageName)) return true
        return try { context.packageManager.resolveContentProvider(authority!!, 0)?.packageName == context.packageName } catch (_: Exception) { false }
    }

    private fun describe(resolver: ContentResolver, uri: Uri): Pair<String?, Long> = try {
        resolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME, OpenableColumns.SIZE), null, null, null)?.use { cursor ->
            if (!cursor.moveToFirst()) return@use null to -1L
            val nameColumn = cursor.getColumnIndex(OpenableColumns.DISPLAY_NAME)
            val sizeColumn = cursor.getColumnIndex(OpenableColumns.SIZE)
            val name = if (nameColumn >= 0 && !cursor.isNull(nameColumn)) cursor.getString(nameColumn) else null
            val size = if (sizeColumn >= 0 && !cursor.isNull(sizeColumn)) cursor.getLong(sizeColumn) else -1L
            name to size
        } ?: (null to -1L)
    } catch (_: Exception) { null to -1L }

    /**
     * How many bytes a shared file may take, or null when it does not fit. The
     * import makes another copy in the archive before this one is released, so
     * the file has to fit twice, with a margin left for everything else.
     * [declared] is the provider's size (negative when unknown).
     */
    internal fun copyBudget(declared: Long, usable: Long): Long? {
        val budget = (usable - SPACE_MARGIN) / 2
        if (budget <= 0) return null
        if (declared > budget) return null
        return budget
    }

    private fun systemExtension(mime: String): String? =
        try { MimeTypeMap.getSingleton().getExtensionFromMimeType(mime) } catch (_: Throwable) { null }

    /** A name whose extension the archive accepts; Opus voice notes are Ogg files. */
    internal fun archiveName(name: String?, mime: String?, extensionFor: (String) -> String? = ::systemExtension): String? {
        val clean = name?.substringAfterLast('/')?.filter { !it.isISOControl() }?.trim()?.takeIf { it.isNotEmpty() && it != "." && it != ".." }
        val dot = clean?.lastIndexOf('.') ?: -1
        val stem = if (clean != null && dot > 0) clean.substring(0, dot) else clean
        val given = if (clean != null && dot > 0) clean.substring(dot + 1).lowercase() else null
        val type = mime?.substringBefore(';')?.trim()?.lowercase()
        val fromMime = when (type) {
            "audio/mpeg", "audio/mp3" -> "mp3"
            "audio/mp4", "audio/m4a", "audio/x-m4a", "audio/aac-adts" -> "m4a"
            "audio/aac" -> "aac"
            "audio/flac", "audio/x-flac" -> "flac"
            "audio/ogg", "audio/opus", "application/ogg" -> "ogg"
            "audio/wav", "audio/x-wav", "audio/wave", "audio/vnd.wave" -> "wav"
            // Only audio types: a video is not taken in because its extension is known.
            else -> type?.takeIf { it.startsWith("audio/") }?.let(extensionFor)
        }
        val extension = when {
            given != null && given in supported -> given
            given == "opus" || given == "oga" -> "ogg"
            else -> fromMime?.takeIf { it in supported }
        } ?: return null
        return "${stem ?: "Audio"}.$extension"
    }

    private fun copy(context: Context, uri: Uri, intentType: String?) {
        var error: String? = null
        val directory = directory(context)
        var part: File? = null
        var nameFile: File? = null
        try {
            val resolver = context.contentResolver
            if (isOwnProvider(context, uri)) throw SecurityException("Own provider")
            directory.mkdirs()
            val (displayName, declared) = describe(resolver, uri)
            val name = archiveName(displayName, resolver.getType(uri) ?: intentType)
            val budget = copyBudget(declared, directory.usableSpace)
            if (name == null) error = "errors.audioFormatUnsupported"
            else if (budget == null) error = "errors.sharedAudioNoSpace"
            else {
                val id = UUID.randomUUID().toString()
                val extension = name.substringAfterLast('.')
                val file = File(directory, "$id.$extension")
                part = File(directory, "$id.$extension$PART")
                val input = resolver.openInputStream(uri) ?: throw IOException("No stream")
                var written = 0L
                input.use { source ->
                    requireNotNull(part).outputStream().use { output ->
                        val buffer = ByteArray(1024 * 1024)
                        while (true) {
                            val count = source.read(buffer)
                            if (count < 0) break
                            written += count
                            // The provider's size may be wrong or unknown: never fill the device.
                            if (written > budget) throw NoSpace()
                            output.write(buffer, 0, count)
                        }
                    }
                }
                if (written == 0L) error = "errors.audioRead"
                else {
                    nameFile = File(directory, "$id$NAME").also { it.writeText(name) }
                    if (!requireNotNull(part).renameTo(file)) throw IOException("Rename failed")
                    part = null; nameFile = null
                }
            }
        } catch (failure: Exception) {
            Log.e(TAG, "Shared audio copy failed", failure)
            error = if (failure is NoSpace || failure.message?.contains("ENOSPC") == true) "errors.sharedAudioNoSpace" else "errors.audioRead"
        } finally {
            part?.delete()
            nameFile?.delete()
        }
        synchronized(this) {
            copying--
            error?.let { failed += it }
        }
    }
}
