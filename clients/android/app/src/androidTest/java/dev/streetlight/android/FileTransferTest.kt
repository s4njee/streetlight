package dev.streetlight.android

import androidx.test.ext.junit.runners.AndroidJUnit4
import androidx.test.platform.app.InstrumentationRegistry
import java.io.File
import org.junit.Assert.*
import org.junit.Test
import org.junit.runner.RunWith

/** Files each way (DESK-4): what the strip shows of the host's offer, and jobs from the bridge. */
@RunWith(AndroidJUnit4::class)
class FileTransferTest {
    private val context = InstrumentationRegistry.getInstrumentation().targetContext

    @Test fun anOfferReadsAsAFileOrAFolder() {
        val file = FileOffer.parse("""{"id":7,"manifest":{"name":"report.pdf","contents":{"File":{"size":4096}}}}""")
        assertEquals(FileOffer(file.json, "report.pdf", 4096, folder = false), file)
        val folder = FileOffer.parse("""{"id":8,"manifest":{"name":"photos","contents":{"Folder":[
            {"path":["a"],"kind":"Directory"},{"path":["a","b.jpg"],"kind":{"File":{"size":10}}},{"path":["c.jpg"],"kind":{"File":{"size":5}}}]}}}""")
        assertTrue(folder.folder)
        assertEquals("a folder's size is its files'", 15L, folder.size)
    }

    @Test fun failuresReadAsWords() {
        assertTrue(ViewerFiles.describe("file transfer failed: DestinationExists").startsWith("Something with that name"))
        assertEquals("The transfer did not complete.", ViewerFiles.describe(null))
        assertEquals("unknown text as it is", "desktop session changed", ViewerFiles.describe("desktop session changed"))
    }

    @Test fun theBridgeMakesASendJobAndEndsIt() {
        val dir = File(context.cacheDir, "file-transfer-test").apply { deleteRecursively(); mkdirs() }
        val source = File(dir, "note.txt").apply { writeText("hello") }
        val job = RustBindings.fileJobSend(source.absolutePath)
        assertNotEquals(0L, job)
        assertEquals("note.txt", RustBindings.fileJobName(job))
        assertArrayEquals(longArrayOf(0, 0, 5), RustBindings.fileJobProgress(job))
        RustBindings.fileJobEnd(0, 0, job)
        assertThrows(IllegalStateException::class.java) { RustBindings.fileJobProgress(job) }
        assertThrows(IllegalStateException::class.java) { RustBindings.fileJobSend(File(dir, "missing").absolutePath) }
        dir.deleteRecursively()
    }
}
