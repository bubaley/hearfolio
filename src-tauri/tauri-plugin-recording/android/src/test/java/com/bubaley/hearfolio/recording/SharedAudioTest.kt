package com.bubaley.hearfolio.recording

import org.junit.Assert.*
import org.junit.Test

// Pure JVM: no MimeTypeMap (an unmocked android.jar stub here), the system lookup is injected.
class SharedAudioTest {
    private val noSystemTypes: (String) -> String? = { null }

    @Test fun sharedFilesKeepTheirNameWithAnExtensionTheArchiveAccepts() {
        assertEquals("Interview.m4a", SharedAudio.archiveName("Interview.m4a", "audio/mp4", noSystemTypes))
        // Voice notes: Opus in Ogg is imported as .ogg.
        assertEquals("PTT-20261209.ogg", SharedAudio.archiveName("PTT-20261209.opus", "audio/ogg", noSystemTypes))
        assertEquals("voice.ogg", SharedAudio.archiveName("voice.oga", null, noSystemTypes))
        // No usable extension in the name: the MIME type decides.
        assertEquals("track.mp3", SharedAudio.archiveName("track", "audio/mpeg", noSystemTypes))
        assertEquals("Audio.wav", SharedAudio.archiveName(null, "audio/x-wav; rate=16000", noSystemTypes))
        // Audio-only MP4 keeps its name; path components never reach the file name.
        assertEquals("clip.mp4", SharedAudio.archiveName("../clip.mp4", "audio/mp4", noSystemTypes))
        assertNull(SharedAudio.archiveName("notes.txt", null, noSystemTypes))
    }

    @Test fun theSystemTableIsAskedOnlyAboutAudioTypes() {
        val asked = mutableListOf<String>()
        val table: (String) -> String? = { asked += it; if (it == "audio/x-ms-wma") "wma" else "mp4" }
        // Known to the system but not to the archive.
        assertNull(SharedAudio.archiveName("song", "audio/x-ms-wma", table))
        // A video is not taken in because the system knows its extension.
        assertNull(SharedAudio.archiveName("movie.bin", "video/mp4", table))
        assertEquals(listOf("audio/x-ms-wma"), asked)
    }

    @Test fun ownProvidersAreNeverReadAsSharedAudio() {
        val app = "com.bubaley.hearfolio"
        assertTrue(SharedAudio.isOwnAuthority("$app.hearfolio.files", app))
        assertTrue(SharedAudio.isOwnAuthority("$app.fileprovider", app))
        assertTrue(SharedAudio.isOwnAuthority("other;$app.fileprovider", app))
        assertTrue(SharedAudio.isOwnAuthority(null, app))
        assertFalse(SharedAudio.isOwnAuthority("org.telegram.messenger.provider", app))
        assertFalse(SharedAudio.isOwnAuthority("$app.evil.example", "$app.other"))
    }

    @Test fun aSharedFileMustFitTwiceWithAMarginLeft() {
        val mb = 1024L * 1024
        val usable = SharedAudio.SPACE_MARGIN + 200 * mb
        // The copy and the archive's copy of the import: up to 100 MB fits.
        assertEquals(100 * mb, SharedAudio.copyBudget(100 * mb, usable))
        assertNull(SharedAudio.copyBudget(100 * mb + 1, usable))
        // Unknown size: copied, but never past the budget.
        assertEquals(100 * mb, SharedAudio.copyBudget(-1, usable))
        assertNull(SharedAudio.copyBudget(-1, SharedAudio.SPACE_MARGIN))
    }
}
