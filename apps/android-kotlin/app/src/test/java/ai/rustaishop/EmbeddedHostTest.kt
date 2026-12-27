package ai.rustaishop

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertSame
import org.junit.Assert.assertTrue
import org.junit.Test
import java.io.File
import java.nio.file.Files

/**
 * JVM unit tests for the embedded-host bridge. On the JVM there is no
 * `libhost_android.so`, so loading must fail gracefully (degraded),
 * never throw — that is exactly the production fallback path.
 */
class EmbeddedHostTest {

    @Test
    fun loadFailureIsReportedNotThrown() {
        val state = NativeHost.load()
        assertTrue(
            state is NativeHost.LoadState.Loaded || state is NativeHost.LoadState.Failed,
        )
    }

    @Test
    fun startWithoutLibraryReturnsMissingInsteadOfThrowing() {
        NativeHost.load()
        if (!NativeHost.isLoaded) {
            assertEquals(
                NativeHost.StartResult.LibraryMissing,
                NativeHost.start("/tmp/data", "/tmp/plugins", null),
            )
        }
    }

    @Test
    fun secondLoadIsIdempotent() {
        val first = NativeHost.load()
        val second = NativeHost.load()
        assertSame(first, second)
    }

    @Test
    fun hostandroidAliasDelegatesToCoreCache() {
        // Absent secret -> null, and no Android/Keystore access on this path.
        assertNull(ai.rustaishop.hostandroid.KeystoreBridge.readSecret("definitely_absent_secret"))
    }

    @Test
    fun pluginsReadyDetection() {
        val dir = Files.createTempDirectory("plugins").toFile()
        try {
            assertFalse(EmbeddedHostStarter.isPluginsReady(dir))
            File(dir, "libdemo.so").writeText("")
            assertTrue(EmbeddedHostStarter.isPluginsReady(dir))
        } finally {
            dir.deleteRecursively()
        }

        val empty = Files.createTempDirectory("plugins-empty").toFile()
        try {
            File(empty, EmbeddedHostStarter.EXTRACTED_MARKER).writeText("")
            assertTrue(EmbeddedHostStarter.isPluginsReady(empty))
        } finally {
            empty.deleteRecursively()
        }
    }
}
